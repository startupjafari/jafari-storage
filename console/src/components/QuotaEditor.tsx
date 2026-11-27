import { useId, useState, type FormEvent } from 'react';
import type { Quota, UsageEntry } from '../api/types';
import { exactBytes, formatBytes, formatNumber, parseBytes } from '../lib/format';
import { ConfirmDialog } from './dialog';
import { Meter } from './ui';

/** Usage against a quota, one line per limited dimension. */
export function QuotaUsage({ entry }: { entry: UsageEntry | undefined }) {
  if (!entry) return <span className="muted">—</span>;
  const q = entry.quota;
  if (!q) return <span className="muted">no quota</span>;
  return (
    <div className="quota-usage">
      {q.maxBytes !== null && (
        <div>
          <span className="small">
            {formatBytes(entry.bytes)} / {formatBytes(q.maxBytes)}
          </span>
          <Meter label="Bytes used of quota" value={q.maxBytes > 0 ? entry.bytes / q.maxBytes : 1} />
        </div>
      )}
      {q.maxObjects !== null && (
        <div>
          <span className="small">
            {formatNumber(entry.objects)} / {formatNumber(q.maxObjects)} objects
          </span>
          <Meter label="Objects used of quota" value={q.maxObjects > 0 ? entry.objects / q.maxObjects : 1} />
        </div>
      )}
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
    <form className="quota-editor" onSubmit={submit} noValidate>
      <div className="form-row">
        <div className="field">
          <label htmlFor={bytesId}>Max size</label>
          <input
            id={bytesId}
            value={bytes}
            onChange={(e) => setBytes(e.target.value)}
            placeholder="e.g. 100 GiB"
            inputMode="text"
            aria-describedby={error ? errorId : undefined}
          />
        </div>
        <div className="field">
          <label htmlFor={objectsId}>Max objects</label>
          <input
            id={objectsId}
            value={objects}
            onChange={(e) => setObjects(e.target.value)}
            placeholder="e.g. 1000000"
            inputMode="numeric"
            aria-describedby={error ? errorId : undefined}
          />
        </div>
      </div>
      {error && (
        <p id={errorId} className="form-error" role="alert">
          {error}
        </p>
      )}
      <div className="button-row">
        <button type="submit" className="button button-primary" disabled={busy}>
          {busy ? 'Saving…' : 'Save quota'}
        </button>
        {quota && (
          <button type="button" className="button button-danger-outline" disabled={busy} onClick={() => setConfirmClear(true)}>
            Remove quota
          </button>
        )}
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
