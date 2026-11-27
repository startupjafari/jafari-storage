import { describe, expect, it } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createMemoryHistory } from '@tanstack/react-router';
import { QueryClient } from '@tanstack/react-query';
import { App } from './App';
import { setToken } from '../api/auth';
import { INFO, apiError, json, mockApi, notImplemented } from '../test/mockApi';

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] });
  return render(<App queryClient={queryClient} history={history} />);
}

const GOVERNOR = {
  mode: 'protection',
  pressure: 0.78,
  signals: { cpu: 0.81, memory: 0.4, disk: 0.55, latencyMs: 120 },
  sinceSecs: 42,
  transitions: 3,
  uploadShare: 0.5,
  background: [{ class: 'derived', slots: 1, running: 1 }],
  transfers: { uploadsInFlight: 1, downloadsInFlight: 2, maxConcurrentUploads: 64, maxConcurrentDownloads: 256 },
};

const USAGE = {
  tenants: [{ scope: 'tenant', id: 'tn_default', objects: 10, bytes: 2048, deleteMarkers: 0, quota: null }],
  buckets: [
    {
      scope: 'bucket',
      id: 'bk1',
      name: 'photos',
      tenantId: 'tn_default',
      objects: 10,
      bytes: 2048,
      deleteMarkers: 0,
      quota: { maxBytes: 4096, maxObjects: null },
    },
  ],
};

const INTEGRITY = {
  summary: { unverified: 1, healthy: 1099, corrupted: 0, missing: 0, oldestVerification: null },
  damaged: [],
  next: null,
};

describe('sign in', () => {
  it('asks for the token, checks it, keeps it in sessionStorage and opens the console', async () => {
    const { calls } = mockApi({
      'GET /admin/v1/info': (c) =>
        c.headers.Authorization === 'Bearer right' ? json(INFO) : apiError(401, 'Unauthorized', 'invalid'),
      'GET /admin/v1/usage': USAGE,
      'GET /admin/v1/governor': GOVERNOR,
      'GET /admin/v1/integrity': INTEGRITY,
      'GET /admin/v1/cache': notImplemented(),
      'GET /admin/v1/cluster': notImplemented(),
    });
    const user = userEvent.setup();
    renderAt('/');

    const input = await screen.findByLabelText('Admin token');
    await user.type(input, 'wrong');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('not accepted');
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull();

    await user.clear(input);
    await user.type(input, 'right');
    await user.click(screen.getByRole('button', { name: 'Sign in' }));
    expect(await screen.findByRole('heading', { name: 'Overview' })).toBeInTheDocument();
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBe('right');
    expect(calls.filter((c) => c.path === '/admin/v1/usage').every((c) => c.headers.Authorization === 'Bearer right')).toBe(
      true,
    );
  });

  it('returns to sign-in when the API answers 401, and signs out on request', async () => {
    setToken('expired');
    mockApi({
      'GET /admin/v1/info': apiError(401, 'Unauthorized', 'invalid or missing bearer token'),
      'GET /admin/v1/access-keys': apiError(401, 'Unauthorized', 'invalid or missing bearer token'),
    });
    renderAt('/access-keys');
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('session ended');
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull();
  });
});

describe('overview', () => {
  it('shows node, governor and integrity, and "not configured" for cache and cluster', async () => {
    setToken('t');
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/usage': USAGE,
      'GET /admin/v1/governor': GOVERNOR,
      'GET /admin/v1/integrity': INTEGRITY,
      'GET /admin/v1/cache': notImplemented(),
      'GET /admin/v1/cluster': notImplemented(),
    });
    renderAt('/');
    expect(await screen.findByText('kz-ala-1')).toBeInTheDocument();
    expect(await screen.findByText('Protection')).toBeInTheDocument();
    expect(screen.getByText('3h 2m')).toBeInTheDocument();
    expect(await screen.findByText('1,099')).toBeInTheDocument();
    expect(await screen.findByText('Smart Cache is not configured on this node.')).toBeInTheDocument();
    expect(await screen.findByText('Cluster is not configured on this node.')).toBeInTheDocument();
    await user().click(screen.getByRole('button', { name: 'Sign out' }));
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument();
    expect(window.sessionStorage.getItem('jafari.admin.token')).toBeNull();
  });
});

function user() {
  return userEvent.setup();
}

describe('cluster', () => {
  it('shows a friendly state when placement is not configured', async () => {
    setToken('t');
    mockApi({ 'GET /admin/v1/info': INFO, 'GET /admin/v1/cluster': notImplemented() });
    renderAt('/cluster');
    expect(await screen.findByText('Placement (cluster) is not configured on this node.')).toBeInTheDocument();
  });

  it('lists nodes and drains one after confirmation', async () => {
    setToken('t');
    const now = new Date().toISOString();
    const node = (id: string, state: string, live: boolean) => ({
      id,
      url: `http://${id}:9100`,
      zone: 'a',
      jurisdiction: 'kz',
      weight: 100,
      state,
      capacityTotal: 1000,
      capacityAvailable: 250,
      version: '0.5.0',
      startedAt: now,
      heartbeatAt: now,
      live,
    });
    const { calls } = mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/cluster': {
        enabled: true,
        node: { id: 'n1', zone: 'a', jurisdiction: 'kz', url: 'http://n1:9100' },
        replicas: 2,
        writeQuorum: 1,
        nodeTimeoutSecs: 30,
        nodes: [node('n1', 'active', true), node('n2', 'active', false)],
        locations: [{ location: 'node:n1', blobs: 5, bytes: 4096, damaged: 1 }],
      },
      'POST /admin/v1/cluster/nodes/n2/state': (c) => json({ id: 'n2', state: JSON.parse(c.body ?? '{}').state }),
    });
    const u = user();
    renderAt('/cluster');
    const table = await screen.findByRole('region', { name: 'Nodes (2)' });
    const row = within(table).getByText('n2').closest('tr') as HTMLElement;
    expect(within(row).getByText('down')).toBeInTheDocument();
    await u.click(within(row).getByRole('button', { name: 'Drain' }));
    const dialog = await screen.findByRole('alertdialog', { name: 'Drain node n2?' });
    await u.click(within(dialog).getByRole('button', { name: 'Drain' }));
    await waitFor(() => expect(calls.some((c) => c.method === 'POST' && c.path.endsWith('/n2/state'))).toBe(true));
    const post = calls.find((c) => c.method === 'POST');
    expect(JSON.parse(post?.body ?? '{}')).toEqual({ state: 'draining' });
    expect(await screen.findByText('Node n2 is now draining')).toBeInTheDocument();
    expect(screen.getByText('node:n1')).toBeInTheDocument();
  });
});

describe('access keys', () => {
  it('creates a key and shows its secret once with a warning', async () => {
    setToken('t');
    let created = false;
    const { calls } = mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/buckets': { buckets: [{ name: 'photos', tenantId: 'tn', region: 'r', versioning: 'disabled', createdAt: new Date().toISOString() }] },
      'GET /admin/v1/access-keys': () =>
        json({
          accessKeys: created
            ? [
                {
                  accessKeyId: 'JSAKNEW',
                  tenantId: 'tn',
                  userId: 'u',
                  role: 'read-only',
                  status: 'active',
                  bucketScope: ['photos'],
                  description: 'ci',
                  createdAt: new Date().toISOString(),
                },
              ]
            : [],
        }),
      'POST /admin/v1/access-keys': () => {
        created = true;
        return json(
          { accessKeyId: 'JSAKNEW', secretAccessKey: 's3cr3t-value', role: 'read-only', note: 'shown once' },
          201,
        );
      },
    });
    const u = user();
    renderAt('/access-keys');
    expect(await screen.findByText('No access keys yet')).toBeInTheDocument();
    await u.click(screen.getByRole('button', { name: 'Create key' }));
    const dialog = await screen.findByRole('dialog', { name: 'Create access key' });
    await u.click(within(dialog).getByLabelText(/Read-only/));
    await u.click(await within(dialog).findByLabelText('photos'));
    await u.type(within(dialog).getByLabelText('Description'), 'ci');
    await u.click(within(dialog).getByRole('button', { name: 'Create key' }));

    const secret = await screen.findByRole('dialog', { name: 'New access key' });
    expect(within(secret).getByText('s3cr3t-value')).toBeInTheDocument();
    expect(within(secret).getByRole('alert')).toHaveTextContent('shown only this once');
    const post = calls.find((c) => c.method === 'POST');
    expect(JSON.parse(post?.body ?? '{}')).toEqual({ role: 'read-only', description: 'ci', bucketScope: ['photos'] });

    await u.click(within(secret).getByRole('button', { name: 'I have stored the secret' }));
    await waitFor(() => expect(screen.queryByText('s3cr3t-value')).toBeNull());
    expect(await screen.findByText('JSAKNEW')).toBeInTheDocument();
  });
});

describe('backends', () => {
  it('shows the 409 "in use" message when a backend cannot be deleted', async () => {
    setToken('t');
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/cluster': notImplemented(),
      'GET /admin/v1/backends': {
        backends: [
          {
            id: 'bk1',
            name: 'r2-eu',
            kind: 'r2',
            endpoint: 'https://r2.example',
            region: 'auto',
            bucket: 'b',
            prefix: '',
            pathStyle: true,
            accessKey: 'AK',
            jurisdiction: 'eu',
            enabled: true,
            createdAt: new Date().toISOString(),
          },
        ],
      },
      'DELETE /admin/v1/backends/bk1': apiError(
        409,
        'BackendInUse',
        'the backend still holds copies or has an unfinished migration; recall the data first',
      ),
    });
    const u = user();
    renderAt('/backends');
    expect(await screen.findByText('r2-eu')).toBeInTheDocument();
    expect(await screen.findByText(/Placement is not configured on this node/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add backend' })).toBeDisabled();
    await u.click(screen.getByRole('button', { name: 'Delete' }));
    const dialog = await screen.findByRole('alertdialog', { name: 'Delete backend r2-eu?' });
    await u.click(within(dialog).getByRole('button', { name: 'Delete backend' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('still holds copies');
  });
});

describe('search', () => {
  it('renders results with highlighted snippets, never as HTML', async () => {
    setToken('t');
    const { calls } = mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/buckets': { buckets: [] },
      'GET /admin/v1/search': { enabled: true, embedder: null, index: { documents: 3, embedded: 0, models: [] } },
      'GET /admin/v1/search/query': {
        results: [
          {
            bucket: 'docs',
            key: 'reports/q3.txt',
            versionId: 'v1',
            contentType: 'text/plain',
            intent: null,
            size: 1234,
            lastModified: new Date().toISOString(),
            score: 0.5,
            snippet: 'the [budget] <img src=x onerror=alert(1)>',
          },
        ],
      },
    });
    const u = user();
    const { container } = renderAt('/search');
    const box = await screen.findByLabelText('Query');
    await screen.findByText('none (text search only)');
    await u.selectOptions(screen.getByLabelText('Mode'), 'text');
    await u.type(box, 'budget');
    await u.click(screen.getByRole('button', { name: 'Search' }));
    expect(await screen.findByText('docs/reports/q3.txt')).toBeInTheDocument();
    expect(container.querySelector('mark')?.textContent).toBe('budget');
    expect(container.querySelector('.result img')).toBeNull();
    const query = calls.find((c) => c.path === '/admin/v1/search/query')?.query;
    expect(query?.get('q')).toBe('budget');
    expect(query?.get('mode')).toBe('text');
  });
});
