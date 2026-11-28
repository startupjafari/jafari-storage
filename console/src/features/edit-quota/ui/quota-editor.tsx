import { useId, useState, type FormEvent } from 'react'
import type { Quota, UsageEntry } from 'shared/api/types'
import { exactBytes, formatBytes, formatNumber, parseBytes } from 'shared/lib/format'
import { Button, FieldError, Input, Label, None, Progress, useConfirm } from 'shared/ui'
import { useI18n } from 'shared/i18n'
import { usageTone } from '../model/usage-tone'

/** Usage against a quota, one line per limited dimension. */
export function QuotaUsage({ entry }: { entry: UsageEntry | undefined }) {
  const { t } = useI18n()
  if (!entry) return <None>{t('quota.unknown')}</None>
  const q = entry.quota
  if (!q) return <None>{t('quota.none')}</None>
  return (
    <div className="flex min-w-0 flex-col gap-2">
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
  const pct = Math.min(100, Math.max(0, share * 100))
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <span className="truncate text-xs text-muted-foreground tabular-nums">{text}</span>
      <Progress
        aria-label={label}
        value={pct}
        className="h-1.5"
        indicatorClassName={usageTone(share * 100)}
      />
    </div>
  )
}

interface Props {
  quota: Quota | null
  busy: boolean
  onSave: (quota: Quota) => void
  onClear: () => void
  /** What removing the quota means, for the confirmation ("Bucket photos will have no limit."). */
  clearMessage: string
}

interface Errors {
  bytes?: string
  objects?: string
  /** Neither limit set: shown at the size field, both fields marked. */
  empty?: string
}

/**
 * A quota form (StudentHub §10.3): label → field → hint → error in the label's row. Errors
 * show after the first attempt to submit and then follow the input.
 */
export function QuotaEditor({ quota, busy, onSave, onClear, clearMessage }: Props) {
  const { t, locale } = useI18n()
  const confirm = useConfirm()
  const [bytes, setBytes] = useState(
    quota?.maxBytes != null ? exactBytes(quota.maxBytes, locale) : '',
  )
  const [objects, setObjects] = useState(quota?.maxObjects != null ? String(quota.maxObjects) : '')
  const [submitted, setSubmitted] = useState(false)
  const bytesId = useId()
  const objectsId = useId()

  function validate(): { errors: Errors; value: Quota } {
    const errors: Errors = {}
    let maxBytes: number | null = null
    let maxObjects: number | null = null
    if (bytes.trim()) {
      maxBytes = parseBytes(bytes)
      if (maxBytes === null) errors.bytes = t('quota.errorSize')
    }
    if (objects.trim()) {
      if (/^\d+$/.test(objects.trim())) maxObjects = Number(objects.trim())
      else errors.objects = t('quota.errorObjects')
    }
    if (!bytes.trim() && !objects.trim()) errors.empty = t('quota.errorEmpty')
    return { errors, value: { maxBytes, maxObjects } }
  }

  const { errors } = validate()
  const shown: Errors = submitted ? errors : {}
  const bytesError = shown.bytes ?? shown.empty

  function submit(event: FormEvent) {
    event.preventDefault()
    setSubmitted(true)
    const result = validate()
    if (Object.keys(result.errors).length > 0) return
    onSave(result.value)
  }

  async function clear() {
    const ok = await confirm({
      title: t('quota.confirmTitle'),
      description: clearMessage,
      confirmLabel: t('quota.remove'),
      destructive: true,
    })
    if (ok) onClear()
  }

  return (
    <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
      <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
        <div className="flex flex-col gap-2">
          <Label htmlFor={bytesId}>{t('quota.maxSize')}</Label>
          <Input
            id={bytesId}
            value={bytes}
            onChange={(e) => setBytes(e.target.value)}
            placeholder={t('quota.maxSizePlaceholder')}
            aria-invalid={bytesError ? true : undefined}
          />
          <p className="text-xs text-muted-foreground">{t('quota.maxSizeHint')}</p>
          <FieldError>{bytesError}</FieldError>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor={objectsId}>{t('quota.maxObjects')}</Label>
          <Input
            id={objectsId}
            value={objects}
            onChange={(e) => setObjects(e.target.value)}
            placeholder={t('quota.maxObjectsPlaceholder')}
            inputMode="numeric"
            aria-invalid={shown.objects || shown.empty ? true : undefined}
          />
          <p className="text-xs text-muted-foreground">{t('quota.maxObjectsHint')}</p>
          <FieldError>{shown.objects}</FieldError>
        </div>
      </div>
      {/* StudentHub's form actions (DESIGN_SYSTEM §10.3): together on the right, the
          primary one last; on phones a full-width column with the primary one on top. */}
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
        {quota && (
          <Button
            type="button"
            variant="destructive"
            className="w-full sm:w-auto"
            disabled={busy}
            onClick={() => void clear()}
          >
            {t('quota.remove')}
          </Button>
        )}
        <Button type="submit" loading={busy} className="w-full sm:w-auto">
          {t('quota.save')}
        </Button>
      </div>
    </form>
  )
}
