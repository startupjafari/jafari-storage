import { useId, useState, type FormEvent } from 'react';
import type { Quota, UsageEntry } from '../api/types';
import { exactBytes, formatBytes, formatNumber, parseBytes } from '../lib/format';
import { ConfirmDialog } from './dialog';
import { Button } from './ui/button';
import { Field } from './ui/field';
import { Input } from './ui/input';
import { Progress, usageTone } from './ui/progress';
import { None } from './data';

/** Usage against a quota, one line per limited dimension. */
export function QuotaUsage({ entry }: { entry: UsageEntry | undefined }) {
  if (!entry) return <None>unknown</None>;
  const q = entry.quota;
  if (!q) return <None>no quota</None>;
  return (
    <div className="flex min-w-36 flex-col gap-2">
      {q.maxBytes !== null && (
        <QuotaLine
          text={`${formatBytes(entry.bytes)} of ${formatBytes(q.maxBytes)}`}
          label="Bytes used of quota"
          share={q.maxBytes > 0 ? entry.bytes / q.maxBytes : 1}
        />
      )}
      {q.maxObjects !== null && (
        <QuotaLine
          text={`${formatNumber(entry.objects)} of ${formatNumber(q.maxObjects)} objects`}
          label="Objects used of quota"
          share={q.maxObjects > 0 ? entry.objects / q.maxObjects : 1}
        />
      )}
    </div>
  );
}

function QuotaLine({ text, label, share }: { text: string; label: string; share: number }) {
  const pct = share * 100;
  return (
    <div className="flex flex-col gap-1">
      <span className="text-xs whitespace-nowrap text-muted-foreground tabular-nums">{text}</span>
      <Progress label={label} value={pct} className="h-1.5" indicatorClassName={usageTone(pct)} />
    </div>
  );
}

interface Props {
  quota: Quota | null;
  busy: boolean;
  onSave: (quota: Quota) => void;
  onClear: () => void;
  /** What the quota applies to, for labels ("bucket photos"). */
  subject: string;
}

export function QuotaEditor({ quota, busy, onSave, onClear, subject }: Props) {
  const [bytes, setBytes] = useState(quota?.maxBytes != null ? exactBytes(quota.maxBytes) : '');
  const [objects, setObjects] = useState(quota?.maxObjects != null ? String(quota.maxObjects) : '');
  const [error, setError] = useState<string | null>(null);
  const [confirmClear, setConfirmClear] = useState(false);
  const bytesId = useId();
  const objectsId = useId();
  const errorId = useId();

  function submit(event: FormEvent) {
    event.preventDefault();
    let maxBytes: number | null = null;
    let maxObjects: number | null = null;
    if (bytes.trim()) {
      maxBytes = parseBytes(bytes);
      if (maxBytes === null) {
        setError('Max size: a number with an optional unit, e.g. 500 MiB or 2 TiB.');
        return;
      }
    }
    if (objects.trim()) {
      if (!/^\d+$/.test(objects.trim())) {
        setError('Max objects: a whole number.');
        return;
      }
      maxObjects = Number(objects.trim());
    }
    if (maxBytes === null && maxObjects === null) {
      setError('Set a size and/or an object limit (use “Remove quota” to clear it).');
      return;
    }
    setError(null);
    onSave({ maxBytes, maxObjects });
  }

  return (
    <form className="flex flex-col gap-4" onSubmit={submit} noValidate>
      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <Field id={bytesId} label="Max size" hint="With a unit: MiB, GiB, TiB.">
          <Input
            id={bytesId}
            value={bytes}
            onChange={(e) => setBytes(e.target.value)}
            placeholder="e.g. 100 GiB"
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
          />
        </Field>
        <Field id={objectsId} label="Max objects" hint="Leave empty for no limit.">
          <Input
            id={objectsId}
            value={objects}
            onChange={(e) => setObjects(e.target.value)}
            placeholder="e.g. 1000000"
            inputMode="numeric"
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? errorId : undefined}
          />
        </Field>
      </div>
      {error && (
        <p id={errorId} className="text-sm text-destructive" role="alert">
          {error}
        </p>
      )}
      <div className="flex flex-col-reverse gap-2 sm:flex-row sm:items-center sm:justify-between">
        {quota ? (
          <Button variant="destructive" disabled={busy} onClick={() => setConfirmClear(true)}>
            Remove quota
          </Button>
        ) : (
          <span />
        )}
        <Button type="submit" loading={busy}>
          Save quota
        </Button>
      </div>
      {confirmClear && (
        <ConfirmDialog
          title="Remove quota?"
          confirmLabel="Remove quota"
          danger
          busy={busy}
          onCancel={() => setConfirmClear(false)}
          onConfirm={() => {
            onClear();
            setConfirmClear(false);
          }}
        >
          {subject} will have no size or object limit.
        </ConfirmDialog>
      )}
    </form>
  );
}
