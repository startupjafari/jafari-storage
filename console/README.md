# Jafari Storage console

The web admin console of Jafari Storage (Stage 5, §5.6): a single-page app
over the admin API (`/admin/v1/*`) of one node. React, TypeScript (strict),
Vite, TanStack Router and TanStack Query, styled with Tailwind CSS v4.

## Design

The console follows the StudentHub design system (`studenthub/docs/DESIGN_SYSTEM.md`):
the same oklch "education blue" palette in light and dark, Inter Variable
(bundled from `@fontsource-variable/inter`, no external fonts), one radius root
(`--radius: 0.625rem`), motion tokens and the same component language: a
sidebar with lucide icons, page headers (title, one-line purpose, actions on
the right), section panels with an explanation, metric tiles, tables, status
badges, skeleton loaders, empty states with a next step, toasts (sonner) and
confirm dialogs (Radix). Tokens live in `src/styles.css`; the components are
small shadcn-style copies in `src/components/ui/` (no dependency on
StudentHub).

Every control is a port of StudentHub's own (`apps/web/src/shared/ui/`), with
the same variants, sizes, radii, focus rings and disabled / invalid / loading
states: `Button`, `Input`, `Textarea`, `Select` (Radix; an empty list says
"Empty"), `Checkbox`, `Label`, `FieldError`, `SegmentedTabs`, `Tabs`, `Flag`
and the one size scale `control-size.ts` (sm 2rem · md 2.25rem · lg 2.5rem ·
xl 2.75rem), plus the settings `ToggleSwitch`. Forms follow StudentHub §10.3:
a `Label` → control → hint column (`Field`), the field's error in the label's
row on the right (`FieldError` and the `[data-field-error]` rule in
`styles.css`), shown after the first attempt to submit; errors that belong to
no field stay below the form. On/off states that apply at once (an access key
or backend enabled) are switches, choices of two or three (role, migration
mode) are segmented, longer or optional lists are selects. The theme follows the system unless light or dark is picked in
the sidebar (kept in `localStorage`). Below 1024 px the sidebar becomes a
sheet behind the menu button; layouts are checked down to 375 px.

## Languages

English, Russian and Kazakh (Cyrillic). The switch (EN / RU / ҚАЗ) sits in the
sidebar footer next to the theme switch, in the mobile menu and on the sign-in
page; the choice is kept in `localStorage`, otherwise the browser's language
decides (`ru*` → Russian, `kk*`/`kz*` → Kazakh, anything else → English).
`<html lang>` and the document title follow the language.

Texts live in typed catalogues in `src/i18n/`: `en.ts` is the reference and
defines the shape, `ru.ts` and `kk.ts` must match it key for key (a missing
or extra key fails `npm run lint`). Messages use `{placeholders}`; plurals are
objects of CLDR forms chosen with `Intl.PluralRules` (Russian one / few /
many, Kazakh only `other`, its nouns do not change after numerals); markup
such as `<b>`, `<code>` and `<link>` is rendered by `rich()`, never as HTML.
The top of each catalogue has a glossary so terms stay the same everywhere.
Numbers, sizes (with `КиБ`, `МиБ`… in Russian and Kazakh), dates and relative
times are formatted with `Intl`; where a browser has no Kazakh CLDR data
(Chromium's headless shell, for one) numbers and dates use the same
conventions as Russian and relative times come from the catalogue.

API values shown as badges (states, roles, outcomes) are translated, unknown
ones are shown as sent. Server error messages stay in English: they are shown
as the detail under a translated lead. Product names, ids, keys, bucket names
and API codes (audit actions, `NotImplemented`…) are never translated.

## Screens

| Screen           | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Sign in          | Admin token (`JAFARI_ADMIN__TOKEN`, break-glass), checked against `/admin/v1/info`; and, when the node has `[admin.oidc]`, a "Sign in with …" button for the organisation's OpenID Connect provider (`/admin/v1/auth/config`). The provider sends the browser back to `/console/?login=<one-time code>`, which the console exchanges for a short-lived session token (`POST /admin/v1/auth/session`) and removes from the address; `?loginError=` is explained. Either token is kept in `sessionStorage` only. A 401 anywhere returns here; a 403 (the identity's roles do not allow it) is shown as a permission error. The sidebar shows who is signed in (`/admin/v1/auth/whoami`); signing out ends an OIDC session on the node. |
| Overview         | Dashboard: metric tiles (objects, storage used vs on disk after compression, buckets, data health), "needs attention" list with links (damaged blobs, down nodes, failed jobs and migrations, full quotas, disk, governor pressure), governor mode and signals, node facts and disk, integrity (with "reconcile now"), cache hit rates, cluster summary. Refreshes every 10 s.                                                                                                                                                                                                                                                                                                                                                       |
| Buckets          | Buckets with usage and quotas; tenant quotas. Bucket page: object browser (folders with `/`, paging, object detail with attributes, tags, segments with format/encryption/health/locations, renditions), quota, residency rule (with the violations count and hint), lifecycle preview (dry run) and apply.                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Access keys      | List, create (role, bucket scope, description; the secret is shown once), enable/disable, delete.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Roles & bindings | Roles: built-in ones (view only) and custom ones (create, edit, delete) with permissions from `/admin/v1/rbac/actions`, optionally limited to a bucket and key prefix for data-plane actions. Bindings: give a role to an access key, an OIDC user or an OIDC group; filter by role, paging, remove.                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Intents & jobs   | Intent registry, policy versions (JSON), new versions with server-side validation feedback; jobs with state filter, paging and retry.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Audit log        | Filters (action or area prefix, actor, outcome, time window), paging.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Encryption       | Provider, current key, key usage, compression savings; rotate and re-wrap.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Cluster          | Nodes (zone, jurisdiction, weight, state, liveness, capacity, heartbeat), activate/drain/remove, copies per location.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Backends         | List, add (connectivity checked unless skipped), check, enable/disable, delete (the server refuses while a backend is in use).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Migrations       | Progress, start (copy / move / recall), pause, resume, cancel, roll back. Polls while a migration is active.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Search           | Text / semantic / hybrid query with bucket and prefix filters; snippets are highlighted as text, never as HTML. Index status and reindex.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Cache            | Smart Cache L1/L2 counters and purge.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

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
from other origins (the Inter font files are bundled assets), so it works
under the node's CSP (`default-src 'self'; img-src 'self' data:; style-src
'self' 'unsafe-inline'`); inline styles are only set by React and Radix.

The static files themselves need no authentication; every API call carries
the admin token or the OIDC session token as `Authorization: Bearer …`. OIDC
sign-in is a plain navigation to `/admin/v1/auth/oidc/login` (same origin);
the authorization code flow with PKCE runs between the node and the identity
provider, so no provider token ever reaches the browser.

## Layout

```
src/
  api/        client.ts (fetch, auth header, error envelope), auth.ts (token),
              endpoints.ts (one typed function per endpoint, query keys), types.ts
  app/        App (providers), router (TanStack Router, code-based), Shell, SignIn,
              login-redirect (the end of an OIDC sign-in)
  components/ ui/ (StudentHub controls: button, input, textarea, select,
              checkbox, label, field + field-error, segmented-tabs, tabs,
              toggle-switch, flag, control-size; and card, badge, table, dialog,
              sheet, tooltip, page header, section panel, metric tile, progress,
              alert, empty state), states (loading / error / not configured), data display,
              modal and confirm dialogs, toasts, quota editor
  i18n/       message catalogues (en, ru, kk), plurals and interpolation (core),
              markup in messages (rich), the current language (index)
  lib/        formatting (sizes, times) per language, snippet highlighting, theme, cn(),
              scrolling rows, springs and media queries for the tab rows
  pages/      one file per screen
```
