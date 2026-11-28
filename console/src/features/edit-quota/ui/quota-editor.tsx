import { useId, useState, type FormEvent, type ReactNode } from 'react'
import type { Quota, UsageEntry } from 'shared/api/types'
import { exactBytes, formatBytes, formatNumber, parseBytes } from 'shared/lib/format'
import { ConfirmDialog } from 'shared/ui/legacy/legacy-dialog'
import { Button } from 'shared/ui/legacy/button'
import { Field } from 'shared/ui/legacy/field'
import { Input } from 'shared/ui/legacy/input'
import { FieldError } from 'shared/ui/legacy/field-error'
import { Progress, usageTone } from 'shared/ui/legacy/progress'
import { None } from 'shared/ui/legacy/legacy-data'
import { useI18n } from 'shared/i18n'

/** Usage against a quota, one line per limited dimension. */
export function QuotaUsage({ entry }: { entry: UsageEntry | undefined }) {
  const { t } = useI18n()
  if (!entry) return <None>{t('quota.unknown')}</None>
  const q = entry.quota
  if (!q) return <None>{t('quota.none')}</None>
  return (
    <div className="flex min-w-36 flex-col gap-2">
      {q.maxBytes !== null && (
        <QuotaLine
          text={t('quota.bytesOf', {
            used: formatBytes(entry.bytes),
            total: formatBytes(q.maxBytes),
          })}
          label={t('quota.bytesLabel')}
          share={q.maxBytes > 0 ? entry.bytes / q.maxBytes : 1}
        />
      )}
      {q.maxObjects !== null && (
        <QuotaLine
          text={t('quota.objectsOf', { used: formatNumber(entry.objects), count: q.maxObjects })}
          label={t('quota.objectsLabel')}
          share={q.maxObjects > 0 ? entry.objects / q.maxObjects : 1}
        />
      )}
    </div>
  )
}

function QuotaLine({ text, label, share }: { text: string; label: string; share: number }) {
  const pct = share * 100
  return (
    <div className="flex flex-col gap-1">
      <span className="text-xs whitespace-nowrap text-muted-foreground tabular-nums">{text}</span>
      <Progress label={label} value={pct} className="h-1.5" indicatorClassName={usageTone(pct)} />
    </div>
  )
}

interface Props {
  quota: Quota | null
  busy: boolean
  onSave: (quota: Quota) => void
  onClear: () => void
  /** What removing the quota means, for the confirmation ("Bucket photos will have no limit."). */
  clearMessage: ReactNode
}

export function QuotaEditor({ quota, busy, onSave, onClear, clearMessage }: Props) {
  const { t, locale } = useI18n()
  const [bytes, setBytes] = useState(
    quota?.maxBytes != null ? exactBytes(quota.maxBytes, locale) : '',
  )
  const [objects, setObjects] = useState(quota?.maxObjects != null ? String(quota.maxObjects) : '')
  // Each problem sits at its field; "nothing set" belongs to the form (StudentHub §10.3).
  const [error, setError] = useState<{
    field: 'bytes' | 'objects' | 'form'
    message: string
  } | null>(null)
  const [confirmClear, setConfirmClear] = useState(false)
  const bytesId = useId()
  const objectsId = useId()
  const errorId = useId()

  function submit(event: FormEvent) {
    event.preventDefault()
    let maxBytes: number | null = null
    let maxObjects: number | null = null
    if (bytes.trim()) {
      maxBytes = parseBytes(bytes)
      if (maxBytes === null) {
        setError({ field: 'bytes', message: t('quota.errorSize') })
        return
      }
    }
    if (objects.trim()) {
      if (!/^\d+$/.test(objects.trim())) {
        setError({ field: 'objects', message: t('quota.errorObjects') })
        return
      }
      maxObjects = Number(objects.trim())
    }
    if (maxBytes === null && maxObjects === null) {
      setError({ field: 'form', message: t('quota.errorEmpty') })
      return
    }
    setError(null)
    onSave({ maxBytes, maxObjects })
  }

  return (
    <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
      <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
        <Field
          id={bytesId}
          label={t('quota.maxSize')}
          hint={t('quota.maxSizeHint')}
          error={error?.field === 'bytes' ? error.message : undefined}
          errorId={`${errorId}-bytes`}
        >
          <Input
            id={bytesId}
            value={bytes}
            onChange={(e) => setBytes(e.target.value)}
            placeholder={t('quota.maxSizePlaceholder')}
            aria-invalid={error && error.field !== 'objects' ? true : undefined}
            aria-describedby={
              error && error.field !== 'objects' ? `${errorId}-${error.field}` : undefined
            }
          />
        </Field>
        <Field
          id={objectsId}
          label={t('quota.maxObjects')}
          hint={t('quota.maxObjectsHint')}
          error={error?.field === 'objects' ? error.message : undefined}
          errorId={`${errorId}-objects`}
        >
          <Input
            id={objectsId}
            value={objects}
            onChange={(e) => setObjects(e.target.value)}
            placeholder={t('quota.maxObjectsPlaceholder')}
            inputMode="numeric"
            aria-invalid={error && error.field !== 'bytes' ? true : undefined}
            aria-describedby={
              error && error.field !== 'bytes' ? `${errorId}-${error.field}` : undefined
            }
          />
        </Field>
      </div>
      <FieldError id={`${errorId}-form`}>{error?.field === 'form' && error.message}</FieldError>
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:items-center sm:justify-between">
        {quota ? (
          <Button variant="destructive" disabled={busy} onClick={() => setConfirmClear(true)}>
            {t('quota.remove')}
          </Button>
        ) : (
          <span />
        )}
        <Button type="submit" loading={busy}>
          {t('quota.save')}
        </Button>
      </div>
      {confirmClear && (
        <ConfirmDialog
          title={t('quota.confirmTitle')}
          confirmLabel={t('quota.remove')}
          danger
          busy={busy}
          onCancel={() => setConfirmClear(false)}
          onConfirm={() => {
            onClear()
            setConfirmClear(false)
          }}
        >
          {clearMessage}
        </ConfirmDialog>
      )}
    </form>
  )
}
