import { useId, useState, type FormEvent, type ReactNode } from 'react';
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
import { useI18n } from '../i18n';

const ROLES: Role[] = ['read-write', 'read-only', 'owner'];

const strong = (chunks: ReactNode) => <strong className="font-medium text-foreground">{chunks}</strong>;
const code = (chunks: ReactNode) => <Code>{chunks}</Code>;

const ROLE_TONE: Record<Role, BadgeVariant> = { owner: 'default', 'read-write': 'info', 'read-only': 'secondary' };

export function AccessKeysPage() {
  const { t, rich } = useI18n();
  const list = useQuery({ queryKey: keys.accessKeys, queryFn: api.accessKeys });
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<CreatedKey | null>(null);

  return (
    <Page>
      <PageHeader
        title={t('accessKeys.title')}
        subtitle={t('accessKeys.subtitle')}
        actions={
          <Button size="md" onClick={() => setCreating(true)}>
            <Plus aria-hidden />
            {t('accessKeys.create')}
          </Button>
        }
      />
      <SectionPanel
        icon={<KeyRound aria-hidden />}
        title={t('accessKeys.keys')}
        subtitle={t('accessKeys.keysSubtitle')}
        flush
      >
        <QueryView query={list} skeleton="table">
          {({ accessKeys }) =>
            accessKeys.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<KeyRound />}
                title={t('accessKeys.emptyTitle')}
                description={t('accessKeys.emptyDescription')}
                action={
                  <Button variant="outline" size="md" onClick={() => setCreating(true)}>
                    <Plus aria-hidden />
                    {t('accessKeys.createFirst')}
                  </Button>
                }
              />
            ) : (
              <TableContainer label={t('accessKeys.title')}>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{t('accessKeys.id')}</TableHead>
                      <TableHead>{t('accessKeys.role')}</TableHead>
                      <TableHead className="hidden sm:table-cell">{t('accessKeys.status')}</TableHead>
                      <TableHead className="hidden md:table-cell">{t('accessKeys.buckets')}</TableHead>
                      <TableHead className="hidden lg:table-cell">{t('accessKeys.description')}</TableHead>
                      <TableHead className="hidden xl:table-cell">{t('accessKeys.created')}</TableHead>
                      <TableHead>
                        <span className="sr-only">{t('common.actions')}</span>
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
      <Hint title={t('accessKeys.rolesTitle')}>{rich('accessKeys.rolesHint', { b: strong })}</Hint>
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
  const { t, rich, e } = useI18n();
  const toast = useToast();
  const queryClient = useQueryClient();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const active = k.status === 'active';
  const toggle = useMutation({
    mutationFn: () => api.setAccessKeyStatus(k.accessKeyId, active ? 'disabled' : 'active'),
    onSuccess: () => {
      toast.success(
        active ? t('accessKeys.disabled', { id: k.accessKeyId }) : t('accessKeys.enabled', { id: k.accessKeyId }),
      );
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys });
    },
    onError: (error) => toast.error(error, t('accessKeys.changeFailed')),
  });
  const remove = useMutation({
    mutationFn: () => api.deleteAccessKey(k.accessKeyId),
    onSuccess: () => {
      toast.success(t('accessKeys.deleted', { id: k.accessKeyId }));
      void queryClient.invalidateQueries({ queryKey: keys.accessKeys });
    },
    onError: (error) => toast.error(error, t('accessKeys.deleteFailed')),
    onSettled: () => setConfirmDelete(false),
  });
  return (
    <TableRow className={!active ? 'text-muted-foreground' : undefined}>
      <TableCell>
        <Code>{k.accessKeyId}</Code>
      </TableCell>
      <TableCell>
        <Badge variant={ROLE_TONE[k.role] ?? 'secondary'}>{e('role', k.role)}</Badge>
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <Badge variant={active ? 'success' : 'secondary'}>{e('keyStatus', k.status)}</Badge>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {k.bucketScope?.length ? k.bucketScope.join(t('common.listSeparator')) : <None>{t('accessKeys.allBuckets')}</None>}
      </TableCell>
      <TableCell className="hidden max-w-64 break-words lg:table-cell">{k.description ?? <None />}</TableCell>
      <TableCell className="hidden text-muted-foreground xl:table-cell">
        <RelativeTime iso={k.createdAt} />
      </TableCell>
      <TableCell>
        <TableActions>
          <Button variant="ghost" size="sm" onClick={() => toggle.mutate()} loading={toggle.isPending}>
            {active ? <PowerOff aria-hidden /> : <Power aria-hidden />}
            <ActionLabel>{active ? t('common.disable') : t('common.enable')}</ActionLabel>
          </Button>
          <Button variant="destructive" size="sm" onClick={() => setConfirmDelete(true)} disabled={remove.isPending}>
            <Trash2 aria-hidden />
            <ActionLabel>{t('common.delete')}</ActionLabel>
          </Button>
        </TableActions>
        {confirmDelete && (
          <ConfirmDialog
            title={t('accessKeys.deleteTitle')}
            confirmLabel={t('accessKeys.deleteConfirm')}
            danger
            busy={remove.isPending}
            onCancel={() => setConfirmDelete(false)}
            onConfirm={() => remove.mutate()}
          >
            {rich('accessKeys.deleteBody', { id: k.accessKeyId, code })}
          </ConfirmDialog>
        )}
      </TableCell>
    </TableRow>
  );
}

function CreateKeyDialog({ onClose, onCreated }: { onClose: () => void; onCreated: (k: CreatedKey) => void }) {
  const { t } = useI18n();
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
      toast.success(t('accessKeys.createdToast', { id: k.accessKeyId }));
      onCreated(k);
    },
    onError: (error) => toast.error(error, t('accessKeys.createFailed')),
  });

  function submit(event: FormEvent) {
    event.preventDefault();
    create.mutate();
  }

  return (
    <Modal
      title={t('accessKeys.createTitle')}
      description={t('accessKeys.createDescription')}
      onClose={onClose}
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={create.isPending}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" form={formId} loading={create.isPending}>
            {t('accessKeys.create')}
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} className="flex flex-col gap-5">
        <Fieldset legend={t('accessKeys.role')}>
          {ROLES.map((r) => (
            <ChoiceRow key={r} checked={role === r}>
              <Radio name="role" value={r} checked={role === r} onChange={() => setRole(r)} />
              <span>
                <span className="font-medium">{t(`accessKeys.roles.${r}.label`)}</span>{' '}
                <span className="text-muted-foreground">— {t(`accessKeys.roles.${r}.hint`)}</span>
              </span>
            </ChoiceRow>
          ))}
        </Fieldset>
        <Fieldset legend={t('accessKeys.scope')} hint={t('accessKeys.scopeHint')}>
          {buckets.isPending && <span className="text-xs text-muted-foreground">{t('accessKeys.loadingBuckets')}</span>}
          {buckets.data && buckets.data.buckets.length === 0 && (
            <span className="text-xs text-muted-foreground">{t('accessKeys.noBuckets')}</span>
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
        <Field id={descId} label={t('accessKeys.description')} hint={t('accessKeys.descriptionHint')}>
          <Input
            id={descId}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            placeholder={t('accessKeys.descriptionPlaceholder')}
            maxLength={256}
          />
        </Field>
      </form>
    </Modal>
  );
}

function SecretDialog({ created, onClose }: { created: CreatedKey; onClose: () => void }) {
  const { t, e } = useI18n();
  return (
    <Modal
      title={t('accessKeys.secretTitle')}
      description={t('accessKeys.secretRole', { role: e('role', created.role) })}
      onClose={onClose}
      footer={
        <>
          <span />
          <Button onClick={onClose}>{t('accessKeys.secretStored')}</Button>
        </>
      }
    >
      <Alert variant="warning" role="alert" title={t('accessKeys.secretWarnTitle')}>
        {t('accessKeys.secretWarnBody')}
      </Alert>
      <SecretField label={t('accessKeys.id')} value={created.accessKeyId} copyLabel={t('common.copy')} />
      <SecretField label={t('accessKeys.secretLabel')} value={created.secretAccessKey} copyLabel={t('accessKeys.copySecret')} />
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
