import { useId, useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { api, keys } from '../api/endpoints';
import type { AccessKey, CreatedKey, Role } from '../api/types';
import { Badge, Card, CopyButton, Empty, PageHeader, QueryView, RelativeTime, TableWrap } from '../components/ui';
import { ConfirmDialog, Modal } from '../components/dialog';
import { useToast } from '../components/toast';

const ROLES: { value: Role; label: string; hint: string }[] = [
  { value: 'read-write', label: 'Read-write', hint: 'read and write objects' },
  { value: 'read-only', label: 'Read-only', hint: 'read objects only' },
  { value: 'owner', label: 'Owner', hint: 'everything, including bucket settings' },
];

export function AccessKeysPage() {
  const list = useQuery({ queryKey: keys.accessKeys, queryFn: api.accessKeys });
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<CreatedKey | null>(null);

  return (
    <>
      <PageHeader
        title="Access keys"
        description="S3 credentials issued by this node's admin."
        actions={
          <button type="button" className="button button-primary" onClick={() => setCreating(true)}>
            Create key
          </button>
        }
      />
      <Card>
        <QueryView query={list}>
          {({ accessKeys }) =>
            accessKeys.length === 0 ? (
              <Empty>No access keys yet.</Empty>
            ) : (
              <TableWrap label="Access keys">
                <table>
                  <thead>
                    <tr>
                      <th scope="col">Access key ID</th>
                      <th scope="col">Role</th>
                      <th scope="col">Status</th>
                      <th scope="col">Buckets</th>
                      <th scope="col">Description</th>
                      <th scope="col">Created</th>
                      <th scope="col">
                        <span className="sr-only">Actions</span>
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {accessKeys.map((k) => (
                      <KeyRow key={k.accessKeyId} k={k} />
                    ))}
                  </tbody>
                </table>
              </TableWrap>
            )
          }
        </QueryView>
      </Card>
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
    </>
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
    <tr>
      <td>
        <code>{k.accessKeyId}</code>
      </td>
      <td>{k.role}</td>
      <td>
        <Badge tone={active ? 'good' : 'neutral'}>{k.status}</Badge>
      </td>
      <td>{k.bucketScope?.length ? k.bucketScope.join(', ') : <span className="muted">all</span>}</td>
      <td className="break">{k.description ?? <span className="muted">—</span>}</td>
      <td>
        <RelativeTime iso={k.createdAt} />
      </td>
      <td className="actions">
        <button type="button" className="button button-small" onClick={() => toggle.mutate()} disabled={toggle.isPending}>
          {toggle.isPending ? '…' : active ? 'Disable' : 'Enable'}
        </button>
        <button
          type="button"
          className="button button-small button-danger-outline"
          onClick={() => setConfirmDelete(true)}
          disabled={remove.isPending}
        >
          Delete
        </button>
        {confirmDelete && (
          <ConfirmDialog
            title="Delete access key?"
            confirmLabel="Delete key"
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            Clients using <code>{k.accessKeyId}</code> stop working immediately. This cannot be undone; disable the key
            instead if you may need it again.
          </ConfirmDialog>
        )}
      </td>
    </tr>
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
    <Modal title="Create access key" onClose={onClose}>
      <form onSubmit={submit}>
        <fieldset className="field">
          <legend>Role</legend>
          {ROLES.map((r) => (
            <label key={r.value} className="radio">
              <input
                type="radio"
                name="role"
                value={r.value}
                checked={role === r.value}
                onChange={() => setRole(r.value)}
              />
              <span>
                <strong>{r.label}</strong> <span className="muted">— {r.hint}</span>
              </span>
            </label>
          ))}
        </fieldset>
        <fieldset className="field">
          <legend>Bucket scope</legend>
          <span className="hint">Leave all unchecked to allow every bucket.</span>
          {buckets.isPending && <span className="muted small">Loading buckets…</span>}
          {buckets.data && buckets.data.buckets.length === 0 && <span className="muted small">No buckets yet.</span>}
          <div className="checks">
            {buckets.data?.buckets.map((b) => (
              <label key={b.name} className="check">
                <input
                  type="checkbox"
                  checked={scope.includes(b.name)}
                  onChange={(e) =>
                    setScope((s) => (e.target.checked ? [...s, b.name] : s.filter((x) => x !== b.name)))
                  }
                />
                {b.name}
              </label>
            ))}
          </div>
        </fieldset>
        <div className="field">
          <label htmlFor={descId}>Description</label>
          <input
            id={descId}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder="e.g. backup job on host-7"
            maxLength={256}
          />
        </div>
        <div className="button-row">
          <button type="submit" className="button button-primary" disabled={create.isPending}>
            {create.isPending ? 'Creating…' : 'Create key'}
          </button>
          <button type="button" className="button" onClick={onClose} disabled={create.isPending}>
            Cancel
          </button>
        </div>
      </form>
    </Modal>
  );
}

function SecretDialog({ created, onClose }: { created: CreatedKey; onClose: () => void }) {
  return (
    <Modal
      title="New access key"
      onClose={onClose}
      footer={
        <button type="button" className="button button-primary" onClick={onClose}>
          I have stored the secret
        </button>
      }
    >
      <div className="callout callout-warn" role="alert">
        <strong>Copy the secret now.</strong> It is shown only this once and cannot be retrieved later. If it is lost,
        delete the key and create a new one.
      </div>
      <div className="secret">
        <span className="secret-label">Access key ID</span>
        <div className="secret-row">
          <code>{created.accessKeyId}</code>
          <CopyButton text={created.accessKeyId} />
        </div>
      </div>
      <div className="secret">
        <span className="secret-label">Secret access key</span>
        <div className="secret-row">
          <code className="break">{created.secretAccessKey}</code>
          <CopyButton text={created.secretAccessKey} label="Copy secret" />
        </div>
      </div>
      <p className="muted small">Role: {created.role}</p>
    </Modal>
  );
}
