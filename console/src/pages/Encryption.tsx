import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import type { RewrapReport } from '../api/types';
import { Badge, Bytes, Card, Empty, Facts, PageHeader, QueryView, Stat, TableWrap } from '../components/ui';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatNumber, formatPercent } from '../lib/format';

function rewrapSummary(r: RewrapReport): string {
  return `${formatNumber(r.rewrapped)} data keys re-wrapped with ${r.currentKeyId}${
    r.failed ? `, ${formatNumber(r.failed)} failed` : ''
  }${r.remaining ? '; more remain (the maintenance loop continues, or run re-wrap again)' : ''}`;
}

export function EncryptionPage() {
  const toast = useToast();
  const queryClient = useQueryClient();
  const status = useQuery({ queryKey: keys.encryption, queryFn: api.encryption });
  const [confirmRotate, setConfirmRotate] = useState(false);
  const [last, setLast] = useState<RewrapReport | null>(null);

  const done = (r: RewrapReport, what: string) => {
    setLast(r);
    toast.success(`${what}: ${rewrapSummary(r)}`);
    void queryClient.invalidateQueries({ queryKey: keys.encryption });
  };
  const rotate = useMutation({
    mutationFn: api.rotateKek,
    onSuccess: (r) => done(r, 'Key rotated'),
    onError: (e) => toast.error(e, 'Rotation failed'),
    onSettled: () => setConfirmRotate(false),
  });
  const rewrap = useMutation({
    mutationFn: () => api.rewrap(),
    onSuccess: (r) => done(r, 'Re-wrap finished'),
    onError: (e) => toast.error(e, 'Re-wrap failed'),
  });
  const busy = rotate.isPending || rewrap.isPending;

  return (
    <>
      <PageHeader title="Encryption" description="Encryption at rest: key provider, key-encryption keys and their use." />
      <QueryView query={status}>
        {(s) => {
          const configured = s.provider !== null;
          const saved = s.logicalBytes > 0 ? 1 - s.storedBytes / s.logicalBytes : null;
          return (
            <>
              <div className="grid grid-2">
                <Card title="Status">
                  <Facts
                    items={[
                      [
                        'New blobs',
                        s.enabled ? <Badge tone="good">encrypted</Badge> : <Badge tone="warn">not encrypted</Badge>,
                      ],
                      ['Key provider', s.provider ?? <span className="muted">none configured</span>],
                      ['Current key', s.currentKeyId ? <code>{s.currentKeyId}</code> : <span className="muted">—</span>],
                    ]}
                  />
                  <div className="button-row">
                    <button
                      type="button"
                      className="button button-primary"
                      disabled={!configured || busy}
                      onClick={() => setConfirmRotate(true)}
                    >
                      {rotate.isPending ? 'Rotating…' : 'Rotate key'}
                    </button>
                    <button type="button" className="button" disabled={!configured || busy} onClick={() => rewrap.mutate()}>
                      {rewrap.isPending ? 'Re-wrapping…' : 'Re-wrap old data keys'}
                    </button>
                  </div>
                  {!configured && <p className="muted small">Configure a key provider to rotate keys.</p>}
                  {last && (
                    <p className="callout callout-good" role="status">
                      {rewrapSummary(last)}
                    </p>
                  )}
                </Card>
                <Card title="Storage">
                  <div className="stats">
                    <Stat label="Logical" value={<Bytes value={s.logicalBytes} />} />
                    <Stat label="Stored" value={<Bytes value={s.storedBytes} />} />
                    <Stat
                      label="Saved by compression"
                      value={saved === null ? '—' : formatPercent(Math.max(0, saved))}
                    />
                  </div>
                </Card>
              </div>
              <Card title="Key usage">
                {s.keys.length === 0 ? (
                  <Empty>No blobs yet.</Empty>
                ) : (
                  <TableWrap label="Key usage">
                    <table>
                      <thead>
                        <tr>
                          <th scope="col">Key</th>
                          <th scope="col" className="num">
                            Blobs
                          </th>
                          <th scope="col" className="num">
                            Stored
                          </th>
                        </tr>
                      </thead>
                      <tbody>
                        {s.keys.map((k) => (
                          <tr key={k.keyId ?? '(none)'}>
                            <td>
                              {k.keyId ? <code>{k.keyId}</code> : <span className="muted">unencrypted</span>}{' '}
                              {k.current && <Badge tone="good">current</Badge>}
                              {k.keyId && !k.current && <Badge tone="warn">older</Badge>}
                            </td>
                            <td className="num">{formatNumber(k.blobs)}</td>
                            <td className="num">
                              <Bytes value={k.storedBytes} />
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </TableWrap>
                )}
              </Card>
            </>
          );
        }}
      </QueryView>
      {confirmRotate && (
        <ConfirmDialog
          title="Rotate the key-encryption key?"
          confirmLabel="Rotate"
          busy={rotate.isPending}
          onCancel={() => setConfirmRotate(false)}
          onConfirm={() => rotate.mutate()}
        >
          A new key version becomes current for new data, and a first batch of existing data keys is re-wrapped with it.
          Older versions stay available for reading.
        </ConfirmDialog>
      )}
    </>
  );
}
