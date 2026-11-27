import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { api, keys } from '../api/endpoints';
import type { Quota, UsageEntry } from '../api/types';
import { Badge, Bytes, Card, Empty, PageHeader, QueryView, RelativeTime, TableWrap } from '../components/ui';
import { QuotaEditor, QuotaUsage } from '../components/QuotaEditor';
import { Modal } from '../components/dialog';
import { useToast } from '../components/toast';
import { formatNumber } from '../lib/format';

export function BucketsPage() {
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const usage = useQuery({ queryKey: keys.usage, queryFn: api.usage });
  const [filter, setFilter] = useState('');

  const usageByName = new Map<string, UsageEntry>();
  for (const u of usage.data?.buckets ?? []) if (u.name) usageByName.set(u.name, u);

  return (
    <>
      <PageHeader title="Buckets" description="Logical usage, quotas and per-bucket settings." />
      <Card
        title="Buckets"
        actions={
          <input
            type="search"
            className="input-small"
            placeholder="Filter by name"
            aria-label="Filter buckets by name"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
        }
      >
        <QueryView query={buckets}>
          {({ buckets: list }) => {
            const shown = list.filter((b) => b.name.includes(filter.trim()));
            if (list.length === 0) return <Empty>No buckets yet.</Empty>;
            if (shown.length === 0) return <Empty>No bucket matches “{filter}”.</Empty>;
            return (
              <TableWrap label="Buckets">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">Name</th>
                      <th scope="col">Tenant</th>
                      <th scope="col">Versioning</th>
                      <th scope="col" className="num">
                        Objects
                      </th>
                      <th scope="col" className="num">
                        Size
                      </th>
                      <th scope="col">Quota</th>
                      <th scope="col">Created</th>
                    </tr>
                  </thead>
                  <tbody>
                    {shown.map((b) => {
                      const u = usageByName.get(b.name);
                      return (
                        <tr key={b.name}>
                          <td>
                            <Link to="/buckets/$bucket" params={{ bucket: b.name }} className="strong">
                              {b.name}
                            </Link>
                          </td>
                          <td>
                            <code>{b.tenantId}</code>
                          </td>
                          <td>
                            <Badge tone={b.versioning === 'enabled' ? 'info' : 'neutral'}>{b.versioning}</Badge>
                          </td>
                          <td className="num">{u ? formatNumber(u.objects) : '—'}</td>
                          <td className="num">{u ? <Bytes value={u.bytes} /> : '—'}</td>
                          <td className="quota-cell">
                            <QuotaUsage entry={u} />
                          </td>
                          <td>
                            <RelativeTime iso={b.createdAt} />
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </TableWrap>
            );
          }}
        </QueryView>
      </Card>

      <Card title="Tenants">
        <QueryView query={usage}>
          {({ tenants }) =>
            tenants.length === 0 ? (
              <Empty>No tenants with usage yet.</Empty>
            ) : (
              <TableWrap label="Tenants">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">Tenant</th>
                      <th scope="col" className="num">
                        Objects
                      </th>
                      <th scope="col" className="num">
                        Size
                      </th>
                      <th scope="col">Quota</th>
                      <th scope="col">
                        <span className="sr-only">Actions</span>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {tenants.map((t) => (
                      <tr key={t.id}>
                        <td>
                          <code>{t.id}</code>
                        </td>
                        <td className="num">{formatNumber(t.objects)}</td>
                        <td className="num">
                          <Bytes value={t.bytes} />
                        </td>
                        <td className="quota-cell">
                          <QuotaUsage entry={t} />
                        </td>
                        <td className="actions">
                          <TenantQuotaButton tenant={t.id} quota={t.quota} />
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </TableWrap>
            )
          }
        </QueryView>
      </Card>
    </>
  );
}

function TenantQuotaButton({ tenant, quota }: { tenant: string; quota: Quota | null }) {
  const [open, setOpen] = useState(false);
  const toast = useToast();
  const queryClient = useQueryClient();
  const done = () => {
    void queryClient.invalidateQueries({ queryKey: keys.usage });
    setOpen(false);
  };
  const save = useMutation({
    mutationFn: (q: Quota) => api.putTenantQuota(tenant, q),
    onSuccess: () => {
      toast.success(`Quota of tenant ${tenant} saved`);
      done();
    },
    onError: (e) => toast.error(e, 'Could not save the quota'),
  });
  const clear = useMutation({
    mutationFn: () => api.deleteTenantQuota(tenant),
    onSuccess: () => {
      toast.success(`Quota of tenant ${tenant} removed`);
      done();
    },
    onError: (e) => toast.error(e, 'Could not remove the quota'),
  });
  return (
    <>
      <button type="button" className="button button-small" onClick={() => setOpen(true)}>
        Edit quota
      </button>
      {open && (
        <Modal title={`Quota of tenant ${tenant}`} onClose={() => setOpen(false)}>
          <QuotaEditor
            subject={`Tenant ${tenant}`}
            quota={quota}
            busy={save.isPending || clear.isPending}
            onSave={(q) => save.mutate(q)}
            onClear={() => clear.mutate()}
          />
        </Modal>
      )}
    </>
  );
}
