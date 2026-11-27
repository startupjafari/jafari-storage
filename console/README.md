# Jafari Storage console

The web admin console of Jafari Storage (Stage 5, §5.6): a single-page app
over the admin API (`/admin/v1/*`) of one node. React, TypeScript (strict),
Vite, TanStack Router and TanStack Query; no UI kit, a small hand-written
stylesheet with light and dark themes.

## Screens

| Screen | What it does |
| --- | --- |
| Sign in | Admin token (`JAFARI_ADMIN__TOKEN`), checked against `/admin/v1/info`, kept in `sessionStorage` only. A 401 anywhere returns here. |
| Overview | Node info, store counters, usage totals, governor mode and signals, integrity summary (with "reconcile now"), cache hit rates, cluster summary. Refreshes every 10 s. |
| Buckets | Buckets with usage and quotas; tenant quotas. Bucket page: object browser (folders with `/`, paging, object detail with attributes, tags, segments with format/encryption/health/locations, renditions), quota, residency rule (with the violations count and hint), lifecycle preview (dry run) and apply. |
| Access keys | List, create (role, bucket scope, description; the secret is shown once), enable/disable, delete. |
| Intents & jobs | Intent registry, policy versions (JSON), new versions with server-side validation feedback; jobs with state filter, paging and retry. |
| Audit log | Filters (action or area prefix, actor, outcome, time window), paging. |
| Encryption | Provider, current key, key usage, compression savings; rotate and re-wrap. |
| Cluster | Nodes (zone, jurisdiction, weight, state, liveness, capacity, heartbeat), activate/drain/remove, copies per location. |
| Backends | List, add (connectivity checked unless skipped), check, enable/disable, delete (the server refuses while a backend is in use). |
| Migrations | Progress, start (copy / move / recall), pause, resume, cancel, roll back. Polls while a migration is active. |
| Search | Text / semantic / hybrid query with bucket and prefix filters; snippets are highlighted as text, never as HTML. Index status and reindex. |
| Cache | Smart Cache L1/L2 counters and purge. |

Endpoints that need placement (cluster, backends, migrations, cache) answer
`501 NotImplemented` on a node without it; the console shows "not configured
on this node" instead of an error.

## Development

Node 20.19+ (or 22.12+).

```sh
cd console
npm ci
npm run dev
```

The dev server (http://localhost:5173/console/) proxies `/admin` and
`/health` to the admin listener at `http://127.0.0.1:9001`; point it
elsewhere with `JAFARI_ADMIN_URL`:

```sh
JAFARI_ADMIN_URL=http://10.0.0.5:9001 npm run dev
```

Checks:

```sh
npm run lint    # tsc --noEmit (strict)
npm test        # Vitest + Testing Library (jsdom), fetch is mocked
npm run build   # tsc + vite build → dist/
```

## How it is served

`npm run build` writes a static bundle to `console/dist/` with the base path
`/console/`. The node serves it from the admin listener under `/console/`
when `admin.console_dir` points at that directory: same origin as the API,
so the console uses relative URLs and needs no CORS. Unknown paths under
`/console/` fall back to `index.html` (client-side routes such as
`/console/buckets/photos`); files under `/console/assets/` are content-hashed
and cached as immutable. The bundle has no inline scripts and loads nothing
from other origins, so it works under a strict `default-src 'self'` CSP.

The static files themselves need no authentication; every API call carries
the admin token as `Authorization: Bearer …`.

## Layout

```
src/
  api/        client.ts (fetch, auth header, error envelope), auth.ts (token),
              endpoints.ts (one typed function per endpoint, query keys), types.ts
  app/        App (providers), router (TanStack Router, code-based), Shell, SignIn
  components/ ui primitives, dialogs, toasts, quota editor
  lib/        formatting (sizes, times), snippet highlighting, theme
  pages/      one file per screen
```
