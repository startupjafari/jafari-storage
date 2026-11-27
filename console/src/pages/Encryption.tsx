import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRound, Lock, LockOpen, PackageOpen, RefreshCcw, RotateCw, ShieldCheck } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { RewrapReport } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { MetricTile } from '../components/ui/metric-tile';
import { Badge } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Alert } from '../components/ui/alert';
import { EmptyState } from '../components/ui/empty-state';
import { Progress } from '../components/ui/progress';
import { Table, TableBody, TableCell, TableContainer, TableHead, TableHeader, TableRow } from '../components/ui/table';
import { LoadingState, QueryView } from '../components/states';
import { Bytes, Code, Hint, None } from '../components/data';
import { ConfirmDialog } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatBytes, formatNumber, formatPercent } from '../lib/format';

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
    toast.success(what, rewrapSummary(r));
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
  const configured = status.data ? status.data.provider !== null : false;

  return (
    <Page>
      <PageHeader
        title="Encryption"
        subtitle="Data on disk is encrypted. Rotate the master key here and see which key protects how much data."
        actions={
          status.isSuccess && (
            <>
              <Button variant="outline" size="md" disabled={!configured || busy} loading={rewrap.isPending} onClick={() => rewrap.mutate()}>
                <RefreshCcw aria-hidden />
                Re-wrap old data keys
              </Button>
              <Button size="md" disabled={!configured || busy} loading={rotate.isPending} onClick={() => setConfirmRotate(true)}>
                <RotateCw aria-hidden />
                Rotate key
              </Button>
            </>
          )
        }
      />
      <QueryView query={status} skeleton="tiles">
        {(s) => {
          const saved = s.logicalBytes > 0 ? Math.max(0, 1 - s.storedBytes / s.logicalBytes) : null;
          return (
            <>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-4 sh-stagger">
                <MetricTile
                  icon={s.enabled ? Lock : LockOpen}
                  tone={s.enabled ? 'text-success' : 'text-warning'}
                  label="New data"
                  value={s.enabled ? 'Encrypted' : 'Not encrypted'}
                  valueTone={s.enabled ? undefined : 'text-warning'}
                />
                <MetricTile icon={ShieldCheck} label="Key provider" value={s.provider ?? 'None'} hint={s.provider ? undefined : 'Configure one to encrypt and rotate'} />
                <MetricTile icon={KeyRound} tone="text-info" label="Current key" value={s.currentKeyId ?? 'None'} />
                <MetricTile
                  icon={PackageOpen}
                  tone="text-chart-3"
                  label="Saved by compression"
                  value={saved === null ? '—' : formatPercent(saved, 0)}
                  hint={`${formatBytes(s.storedBytes)} on disk for ${formatBytes(s.logicalBytes)} of data`}
                />
              </div>
              {!configured && (
                <Alert variant="warning" title="No key provider is configured">
                  New data is stored unencrypted and keys cannot be rotated. Configure a key provider in the node
                  configuration.
                </Alert>
              )}
              {last && (
                <Alert variant={last.failed ? 'warning' : 'success'} role="status" title="Last run">
                  {rewrapSummary(last)}
                </Alert>
              )}
              <Hint title="How it works.">
                Every blob is encrypted with its own <em>data key</em>. Data keys are locked (“wrapped”) with the{' '}
                <em>key-encryption key</em> (KEK) from the provider. Rotating creates a new KEK version for new data and
                re-wraps existing data keys with it in batches; the data itself is never rewritten. Older KEK versions
                stay readable until nothing uses them.
              </Hint>
              <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
                <SectionPanel
                  className="lg:col-span-2"
                  icon={<KeyRound aria-hidden />}
                  title="Key usage"
                  subtitle="Which KEK version protects how many blobs. After a rotation, older versions drain to zero as data keys are re-wrapped."
                  flush
                >
                  {s.keys.length === 0 ? (
                    <EmptyState className="m-4" icon={<KeyRound />} title="No blobs yet" description="Keys show up here once data is stored." />
                  ) : (
                    <TableContainer label="Key usage">
                      <Table>
                        <TableHeader>
                          <TableRow>
                            <TableHead>Key</TableHead>
                            <TableHead numeric>Blobs</TableHead>
                            <TableHead numeric>Stored</TableHead>
                          </TableRow>
                        </TableHeader>
                        <TableBody>
                          {s.keys.map((k) => (
                            <TableRow key={k.keyId ?? '(none)'}>
                              <TableCell>
                                <span className="inline-flex flex-wrap items-center gap-1.5">
                                  {k.keyId ? <Code>{k.keyId}</Code> : <None>unencrypted</None>}
                                  {k.current && <Badge variant="success">current</Badge>}
                                  {k.keyId && !k.current && <Badge variant="warning">older, re-wrap pending</Badge>}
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
                <SectionPanel title="Storage" subtitle="Data as clients sent it, and what is actually written to disk after compression.">
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between text-xs">
                      <span className="font-medium">Data</span>
                      <span className="tabular-nums text-muted-foreground">{formatBytes(s.logicalBytes)}</span>
                    </div>
                    <Progress label="Data" value={s.logicalBytes > 0 ? 100 : 0} indicatorClassName="bg-muted-foreground/40" />
                  </div>
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between text-xs">
                      <span className="font-medium">On disk</span>
                      <span className="tabular-nums text-muted-foreground">{formatBytes(s.storedBytes)}</span>
                    </div>
                    <Progress
                      label="On disk"
                      value={s.logicalBytes > 0 ? (s.storedBytes / s.logicalBytes) * 100 : 0}
                      indicatorClassName="bg-success"
                    />
                  </div>
                  <p className="text-xs text-muted-foreground">
                    {saved === null ? 'No data yet.' : `Compression saves ${formatPercent(saved, 0)} of the space.`}
                  </p>
                </SectionPanel>
              </div>
            </>
          );
        }}
      </QueryView>
      {status.isPending && <LoadingState shape="block" />}
      {confirmRotate && (
        <ConfirmDialog
          title="Rotate the key-encryption key?"
          confirmLabel="Rotate"
          busy={rotate.isPending}
          onCancel={() => setConfirmRotate(false)}
          onConfirm={() => rotate.mutate()}
        >
          <p>
            A new key version becomes current for new data, and a first batch of existing data keys is re-wrapped with
            it. The rest follow in the background.
          </p>
          <p>Older versions stay available for reading, so nothing becomes unreadable.</p>
        </ConfirmDialog>
      )}
    </Page>
  );
}
