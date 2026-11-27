import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Boxes, ChevronRight, Search, SearchX } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { Quota, UsageEntry } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Input } from '../components/ui/input';
import { EmptyState } from '../components/ui/empty-state';
import {
  Table,
  TableActions,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableHeader,
  TableRow,
} from '../components/ui/table';
import { QueryView } from '../components/states';
import { Bytes, Code, None, RelativeTime } from '../components/data';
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
    <Page>
      <PageHeader
        title="Buckets"
        subtitle="Where objects live. Open a bucket to browse it and set its quota, residency and lifecycle."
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
              placeholder="Filter by name"
              aria-label="Filter buckets by name"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
            />
          </div>
        }
      />
      <SectionPanel
        icon={<Boxes aria-hidden />}
        title="All buckets"
        subtitle="Sizes are what clients stored (before compression). Quotas cap a bucket's size or object count."
        flush
      >
        <QueryView query={buckets} skeleton="table">
          {({ buckets: list }) => {
            const shown = list.filter((b) => b.name.includes(filter.trim()));
            if (list.length === 0)
              return (
                <EmptyState
                  className="m-4"
                  icon={<Boxes />}
                  title="No buckets yet"
                  description={
                    <>
                      Buckets are created with any S3 client, for example{' '}
                      <Code>aws s3 mb s3://photos --endpoint-url https://your-node</Code>. They show up here right away.
                    </>
                  }
                />
              );
            if (shown.length === 0)
              return (
                <EmptyState
                  className="m-4"
                  icon={<SearchX />}
                  title={`No bucket matches “${filter}”`}
                  description="Check the spelling, or clear the filter to see every bucket."
                  action={
                    <Button variant="outline" size="sm" onClick={() => setFilter('')}>
                      Clear filter
                    </Button>
                  }
                />
              );
            return (
              <TableContainer label="Buckets">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Name</TableHead>
                      <TableHead className="hidden md:table-cell">Tenant</TableHead>
                      <TableHead className="hidden sm:table-cell">Versioning</TableHead>
                      <TableHead numeric>Objects</TableHead>
                      <TableHead numeric>Size</TableHead>
                      <TableHead className="hidden md:table-cell">Quota</TableHead>
                      <TableHead className="hidden lg:table-cell">Created</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {shown.map((b) => {
                      const u = usageByName.get(b.name);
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
                            <Badge variant={b.versioning === 'enabled' ? 'info' : 'secondary'}>{b.versioning}</Badge>
                          </TableCell>
                          <TableCell numeric>{u ? formatNumber(u.objects) : <None>—</None>}</TableCell>
                          <TableCell numeric>{u ? <Bytes value={u.bytes} /> : <None>—</None>}</TableCell>
                          <TableCell className="hidden md:table-cell">
                            <QuotaUsage entry={u} />
                          </TableCell>
                          <TableCell className="hidden text-muted-foreground lg:table-cell">
                            <RelativeTime iso={b.createdAt} />
                          </TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
              </TableContainer>
            );
          }}
        </QueryView>
      </SectionPanel>

      <SectionPanel
        title="Tenants"
        subtitle="A tenant owns buckets. A tenant quota caps all of its buckets together."
        flush
      >
        <QueryView query={usage} skeleton="table">
          {({ tenants }) =>
            tenants.length === 0 ? (
              <EmptyState
                className="m-4"
                title="No tenants with data yet"
                description="A tenant appears here once one of its buckets holds an object."
              />
            ) : (
              <TableContainer label="Tenants">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Tenant</TableHead>
                      <TableHead numeric>Objects</TableHead>
                      <TableHead numeric>Size</TableHead>
                      <TableHead className="hidden sm:table-cell">Quota</TableHead>
                      <TableHead>
                        <span className="sr-only">Actions</span>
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
      <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
        {quota ? 'Edit quota' : 'Set quota'}
      </Button>
      {open && (
        <Modal
          title={`Quota of tenant ${tenant}`}
          description="Caps the total size or object count of all buckets of this tenant. Uploads beyond it are refused."
          onClose={() => setOpen(false)}
        >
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
