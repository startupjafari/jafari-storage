import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRound, Plus, Power, PowerOff, Trash2 } from 'lucide-react';
import { api, keys } from '../api/endpoints';
import type { AccessKey, CreatedKey, Role } from '../api/types';
import { Page, PageHeader } from '../components/ui/page-header';
import { SectionPanel } from '../components/ui/section-panel';
import { Badge, type BadgeVariant } from '../components/ui/badge';
import { Button } from '../components/ui/button';
import { Checkbox, Input, Radio } from '../components/ui/input';
import { ChoiceRow, Field, Fieldset } from '../components/ui/field';
import { Alert } from '../components/ui/alert';
import { EmptyState } from '../components/ui/empty-state';
import {
  ActionLabel,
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
import { Code, CopyButton, Hint, None, RelativeTime } from '../components/data';
import { ConfirmDialog, Modal } from '../components/dialog';
import { useToast } from '../components/toast';

const ROLES: { value: Role; label: string; hint: string }[] = [
  { value: 'read-write', label: 'Read-write', hint: 'read and write objects' },
  { value: 'read-only', label: 'Read-only', hint: 'read objects only' },
  { value: 'owner', label: 'Owner', hint: 'everything, including bucket settings' },
];

const ROLE_TONE: Record<Role, BadgeVariant> = { owner: 'default', 'read-write': 'info', 'read-only': 'secondary' };

export function AccessKeysPage() {
  const list = useQuery({ queryKey: keys.accessKeys, queryFn: api.accessKeys });
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<CreatedKey | null>(null);

  return (
    <Page>
      <PageHeader
        title="Access keys"
        subtitle="S3 credentials for applications and people. Each key has a role and can be limited to some buckets."
        actions={
          <Button size="md" onClick={() => setCreating(true)}>
            <Plus aria-hidden />
            Create key
          </Button>
        }
      />
      <SectionPanel
        icon={<KeyRound aria-hidden />}
        title="Keys"
        subtitle="Disable a key to stop it at once and keep the option to enable it again; delete it when it is no longer needed."
        flush
      >
        <QueryView query={list} skeleton="table">
          {({ accessKeys }) =>
            accessKeys.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<KeyRound />}
                title="No access keys yet"
                description="Applications sign their S3 requests with an access key. Create one, then give its ID and secret to the application."
                action={
                  <Button variant="outline" size="md" onClick={() => setCreating(true)}>
                    <Plus aria-hidden />
                    Create the first key
                  </Button>
                }
              />
            ) : (
              <TableContainer label="Access keys">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>Access key ID</TableHead>
                      <TableHead>Role</TableHead>
                      <TableHead className="hidden sm:table-cell">Status</TableHead>
                      <TableHead className="hidden md:table-cell">Buckets</TableHead>
                      <TableHead className="hidden lg:table-cell">Description</TableHead>
                      <TableHead className="hidden xl:table-cell">Created</TableHead>
                      <TableHead>
                        <span className="sr-only">Actions</span>
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {accessKeys.map((k) => (
                      <KeyRow key={k.accessKeyId} k={k} />
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            )
          }
        </QueryView>
      </SectionPanel>
      <Hint title="Roles.">
        <strong className="font-medium text-foreground">Read-only</strong> keys can list and download objects.{' '}
        <strong className="font-medium text-foreground">Read-write</strong> keys can also upload and delete them.{' '}
        <strong className="font-medium text-foreground">Owner</strong> keys can do everything, including changing bucket
        settings. Give each application the smallest role and only the buckets it needs.
      </Hint>
      {creating && (
        <CreateKeyDialog
          onClose={() => setCreating(false)}
          onCreated={(k) => {
            setCreating(false);
            setCreated(k);
          }}
        />
      )}
      {created && <SecretDialog created={created} onClose={() => setCreated(null)} />}
    </Page>
  );
}

function KeyRow({ k }: { k: AccessKey }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const active = k.status === 'active';
  const toggle = useMutation({
    mutationFn: () => api.setAccessKeyStatus(k.accessKeyId, active ? 'disabled' : 'active'),
    onSuccess: () => {
      toast.success(`Key ${k.accessKeyId} ${active ? 'disabled' : 'enabled'}`);
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys });
    },
    onError: (e) => toast.error(e, 'Could not change the key'),
  });
  const remove = useMutation({
    mutationFn: () => api.deleteAccessKey(k.accessKeyId),
    onSuccess: () => {
      toast.success(`Key ${k.accessKeyId} deleted`);
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys });
    },
    onError: (e) => toast.error(e, 'Could not delete the key'),
    onSettled: () => setConfirmDelete(false),
  });
  return (
    <TableRow className={!active ? 'text-muted-foreground' : undefined}>
      <TableCell>
        <Code>{k.accessKeyId}</Code>
      </TableCell>
      <TableCell>
        <Badge variant={ROLE_TONE[k.role] ?? 'secondary'}>{k.role}</Badge>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <Badge variant={active ? 'success' : 'secondary'}>{k.status}</Badge>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {k.bucketScope?.length ? k.bucketScope.join(', ') : <None>all buckets</None>}
      </TableCell>
      <TableCell className="hidden max-w-64 break-words lg:table-cell">{k.description ?? <None />}</TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={k.createdAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          <Button variant="ghost" size="sm" onClick={() => toggle.mutate()} loading={toggle.isPending}>
            {active ? <PowerOff aria-hidden /> : <Power aria-hidden />}
            <ActionLabel>{active ? 'Disable' : 'Enable'}</ActionLabel>
          </Button>
          <Button variant="destructive" size="sm" onClick={() => setConfirmDelete(true)} disabled={remove.isPending}>
            <Trash2 aria-hidden />
            <ActionLabel>Delete</ActionLabel>
          </Button>
        </TableActions>
        {confirmDelete && (
          <ConfirmDialog
            title="Delete access key?"
            confirmLabel="Delete key"
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            Clients using <Code>{k.accessKeyId}</Code> stop working immediately. This cannot be undone; disable the key
            instead if you may need it again.
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  );
}

function CreateKeyDialog({ onClose, onCreated }: { onClose: () => void; onCreated: (k: CreatedKey) => void }) {
  const toast = useToast();
  const queryClient = useQueryClient();
  const buckets = useQuery({ queryKey: keys.buckets, queryFn: api.buckets });
  const [role, setRole] = useState<Role>('read-write');
  const [description, setDescription] = useState('');
  const [scope, setScope] = useState<string[]>([]);
  const descId = useId();
  const formId = useId();
  const create = useMutation({
    mutationFn: () =>
      api.createAccessKey({
        role,
        description: description.trim() || undefined,
        bucketScope: scope.length ? scope : undefined,
      }),
    onSuccess: (k) => {
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys });
      toast.success(`Key ${k.accessKeyId} created`);
      onCreated(k);
    },
    onError: (e) => toast.error(e, 'Could not create the key'),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    create.mutate();
  }

  return (
    <Modal
      title="Create access key"
      description="The secret is shown once, right after creation."
      onClose={onClose}
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={create.isPending}>
            Cancel
          </Button>
          <Button type="submit" form={formId} loading={create.isPending}>
            Create key
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} className="flex flex-col gap-5">
        <Fieldset legend="Role">
          {ROLES.map((r) => (
            <ChoiceRow key={r.value} checked={role === r.value}>
              <Radio name="role" value={r.value} checked={role === r.value} onChange={() => setRole(r.value)} />
              <span>
                <span className="font-medium">{r.label}</span> <span className="text-muted-foreground">— {r.hint}</span>
              </span>
            </ChoiceRow>
          ))}
        </Fieldset>
        <Fieldset legend="Bucket scope" hint="Leave all unchecked to allow every bucket.">
          {buckets.isPending && <span className="text-xs text-muted-foreground">Loading buckets…</span>}
          {buckets.data && buckets.data.buckets.length === 0 && (
            <span className="text-xs text-muted-foreground">No buckets yet.</span>
          )}
          <div className="flex flex-wrap gap-2">
            {buckets.data?.buckets.map((b) => (
              <label
                key={b.name}
                className="flex cursor-pointer items-center gap-2 rounded-xl border border-border px-3 py-2 text-sm hover:bg-muted/40 has-[:checked]:border-primary/50 has-[:checked]:bg-primary/5"
              >
                <Checkbox
                  checked={scope.includes(b.name)}
                  onChange={(e) =>
                    setScope((s) => (e.target.checked ? [...s, b.name] : s.filter((x) => x !== b.name)))
                  }
                />
                {b.name}
              </label>
            ))}
          </div>
        </Fieldset>
        <Field id={descId} label="Description" hint="Who or what uses the key, so you recognise it later.">
          <Input
            id={descId}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="e.g. backup job on host-7"
            maxLength={256}
          />
        </Field>
      </form>
    </Modal>
  );
}

function SecretDialog({ created, onClose }: { created: CreatedKey; onClose: () => void }) {
  return (
    <Modal
      title="New access key"
      description={`Role: ${created.role}`}
      onClose={onClose}
      footer={
        <>
          <span />
          <Button onClick={onClose}>I have stored the secret</Button>
        </>
      }
    >
      <Alert variant="warning" role="alert" title="Copy the secret now.">
        It is shown only this once and cannot be retrieved later. If it is lost, delete the key and create a new one.
      </Alert>
      <SecretField label="Access key ID" value={created.accessKeyId} copyLabel="Copy" />
      <SecretField label="Secret access key" value={created.secretAccessKey} copyLabel="Copy secret" />
    </Modal>
  );
}

function SecretField({ label, value, copyLabel }: { label: string; value: string; copyLabel: string }) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs font-medium text-muted-foreground">{label}</span>
      <div className="flex items-center gap-2 rounded-xl border border-border bg-muted/40 py-1.5 pr-1.5 pl-3">
        <code className="min-w-0 flex-1 font-mono text-sm break-all">{value}</code>
        <CopyButton text={value} label={copyLabel} />
      </div>
    </div>
  );
}
