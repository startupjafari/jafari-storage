# Jafari Storage console

The web admin console of Jafari Storage (Stage 5, §5.6): a single-page app
over the admin API (`/admin/v1/*`) of one node. React, TypeScript (strict),
Vite, TanStack Router and TanStack Query, styled with Tailwind CSS v4.

## Design system

The console is built on StudentHub's rules and components
(`studenthub/docs/DESIGN_SYSTEM.md`, `docs/FRONTEND_RULES.md`): read them before adding a
screen. What that means here:

- **Tokens** — `src/app/globals.css` is StudentHub's `globals.css` (the oklch "education
  blue" palette in light and dark, one radius root `--radius: 0.625rem`, the motion tokens
  and their defaults for `transition-*` and `tw-animate-css`, the scrollbar, the field-error
  row, full-height empty states and skeletons, reduced motion / transparency / more
  contrast), without its product-only sections (season palette, launch splash, student
  card, QR print sheet, rich text). shadcn's Tailwind variants are bundled as
  `src/app/shadcn.css`. Inter Variable comes from `@fontsource-variable/inter`.
- **Components** — `src/shared/ui` holds StudentHub's `shared/ui` files as they are: the
  same markup, classes, sizes (one control scale: sm 2rem · md 2.25rem · lg 2.5rem ·
  xl 2.75rem), variants, states, motion and accessibility. Only framework glue was
  adapted: `next-intl` → the typed catalogues (`ui.*`), `next/link` and router hooks →
  TanStack Router, `next-themes` → `shared/lib/theme`. Screens import from `shared/ui`
  only.
- **Patterns** (DESIGN_SYSTEM §10) — every page is `PageHeader` (title, one-line subtitle,
  tabs and `size="md"` actions on the right) over sections 16 px apart; lists are
  full-height tables (scrolling body, sortable columns, narrow column sets for phones,
  pagination, row actions in a dropdown menu with the dangerous item last); every window
  is a `Modal`, every confirmation `useConfirm` (destructive: a red verb); forms put a
  field's error in its label row (`FieldError`) after the first attempt to submit, and
  show server errors as toasts (`useErrorToast`) — never as banners in the flow; every
  async area has its skeleton, error ("Try again") and empty state (with a next step).
  Console additions: filters that would wrap the header onto a second row (role
  bindings, audit) are a toolbar row on top of their table card, which stays when they
  leave nothing to show; from `lg` the last row of panels takes the free height of the
  page (search results, intents and policy, encryption, cluster, cache: the flex chain
  of `main`, as for full-height tables), while forms and settings stay as tall as their
  content. A page about one thing with several sides (a bucket) keeps its list as the
  main view and puts the rest in header tabs that are part of the address (`?tab=`);
  a row's details open in a `Sheet` (from the right from `lg`, a bottom sheet below
  it; the selected row in the address too) instead of a column that pushes the list.
- **Shell** — StudentHub's AppShell: the sidebar from `lg` (sections with headings, a
  section with pages that folds, the active row `bg-primary/10 text-primary`) with the
  signed-in account at the bottom (avatar with initials; its menu holds the account
  settings, language, theme and sign out); below `lg` the floating bottom navigation
  with the first four sections and a "More" island for the rest, the account and sign
  out. `main` is the one scrolling area and sets the content padding.
- **Code style** — StudentHub's prettier settings (no semicolons, single quotes, width
  100, `npm run format`), kebab-case files, feature-sliced layers (below).

### Ported components

`button`, `input`, `textarea`, `label`, `checkbox`, `select` (+ `select-clear-button`),
`segmented-tabs`, `tabs`, `card`, `badge`, `alert`, `avatar`, `progress`, `skeleton`,
`metric-tile`, `section-panel`, `page-header`, `breadcrumb`, `table` (`TableText`,
`TableEmpty`, `TableSkeletonRows`, `TablePagination`, `useTableSort`, `usePagedSort`,
`useSortState`), `modal`, `dialog`, `alert-dialog`, `confirm-dialog`, `prompt-dialog`,
`sheet`, `dropdown-menu`, `menu-separator`, `row-context-menu`, `anchored-menu`,
`popover`, `tooltip`, `overflow-hint`, `scroll-row`, `empty-state`, `status-screen`,
`error-screen`, `forbidden`, `page-loader`, `field-error`, `flag`, `sonner`,
`mesh-brand-panel`, `auth-split-layout`, `control-size`; and from `shared/lib`: `motion`,
`modal-origin`, `use-back-close`, `use-body-scroll-lock`, `use-dismiss-animation`,
`use-count-up`, `use-bump-key`, `use-escape-back`, `use-scroll-row`, `use-media-query`,
`spring`.

Lifted from StudentHub's account settings into `shared/ui`, as its design system asks on
second use: `toggle-switch`, `setting-row` (`SettingsSection`, `SettingRow`). Console
additions built from the same parts: `TableCursorPagination` / `useCursorPages` (the
admin API pages with `after`/`next` cursors and no total), `query-state` (`ErrorState`,
`NotConfigured`, `QueryView` drawn as StudentHub draws them: `EmptyState`s) and
`data-display` (bytes, relative times, ids, JSON, facts).

Not ported, because nothing in the console needs them: StudentHub's domain widgets
(chat, campus map, stories, media viewer and editor, emoji, rich text and markdown,
file upload, video), the date and time pickers, phone and code inputs, dictionary and
async selects, the stepper, screen stack, mosaic grid, season decorations and the launch
splash.

## Languages

English, Russian and Kazakh (Cyrillic). The language (a flag and the language's own
name, in StudentHub's order: Russian, Kazakh, English) is picked in the account menu, in
the account settings and on the sign-in page; the choice is kept in `localStorage`, otherwise the browser's language
decides (`ru*` → Russian, `kk*`/`kz*` → Kazakh, anything else → English).
`<html lang>` and the document title follow the language.

Texts live in typed catalogues in `src/shared/i18n/`: `en.ts` is the reference and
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

| Screen           | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Sign in          | StudentHub's split screen. Username and password of a console user (`POST /admin/v1/auth/login`) when the node has them (`passwordLogin` in `/admin/v1/auth/config`); a refusal says only "wrong username or password", 429 says how long to wait. "Sign in with …" for the organisation's OpenID Connect provider when the node has `[admin.oidc]`: the provider sends the browser back to `/console/?login=<one-time code>`, which is exchanged for a session token (`POST /admin/v1/auth/session`) and removed from the address. The admin token (`JAFARI_ADMIN__TOKEN`) stays as the break-glass way, behind "Sign in with admin token", checked against `/admin/v1/info`. Every token is kept in `sessionStorage` only. A 401 anywhere returns here. |
| Overview         | Dashboard: metric tiles (objects, storage used vs on disk after compression, buckets, data health), "needs attention" list with links (damaged blobs, down nodes, failed jobs and migrations, full quotas, disk, governor pressure), governor mode and signals, node facts and disk, integrity (with "reconcile now"), cache hit rates, cluster summary. Refreshes every 10 s.                                                                                                                                                                                                                                                                                                                                                                            |
| Buckets          | Buckets with usage and quotas; tenant quotas. Bucket page: tabs in the header (`?tab=`) — Objects (usage tiles and the full-height object browser: folders with `/`, paging, a click or Enter on a row opens the object in a sheet, `?key=`, with tabs for overview, metadata and tags, storage — segments with format/encryption/health/locations — and renditions), Quota (usage and limits), Residency (rule, violations count and hint), Lifecycle (preview as a dry run, apply).                                                                                                                                                                                                                                                                     |
| Access keys      | List, create (role, bucket scope, description; the secret is shown once), enable/disable, delete.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Users            | Console users (`/admin/v1/users`): roles, state, last sign-in, cursor pages; create (username, display name, password, roles when the identity may bind roles), rename, enable/disable, reset password, delete. Changes need `admin:ManageUsers`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Account          | `/account`: profile (display name of a console user), security (change password with the node's policy), preferences (language, theme) and session (identity, roles, expiry, sign out). The admin token and OIDC identities see why their profile and password are not changed here.                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Roles & bindings | Roles: built-in ones (view only) and custom ones (create, edit, delete) with permissions from `/admin/v1/rbac/actions`, optionally limited to a bucket and key prefix for data-plane actions. Bindings: give a role to an access key, an OIDC user or an OIDC group; filter by role, paging, remove.                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Intents & jobs   | Intent registry, policy versions (JSON), new versions with server-side validation feedback; jobs with state filter, paging and retry.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Audit log        | Filters (action or area prefix, actor, outcome, time window), paging.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Encryption       | Provider, current key, key usage, compression savings; rotate and re-wrap.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Cluster          | Nodes (zone, jurisdiction, weight, state, liveness, capacity, heartbeat), activate/drain/remove, copies per location.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Backends         | List, add (connectivity checked unless skipped), check, enable/disable, delete (the server refuses while a backend is in use).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Migrations       | Progress, start (copy / move / recall), pause, resume, cancel, roll back. Polls while a migration is active.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Search           | Text / semantic / hybrid query with bucket and prefix filters; snippets are highlighted as text, never as HTML. Index status and reindex.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Cache            | Smart Cache L1/L2 counters and purge.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

Endpoints that need placement (cluster, backends, migrations, cache) answer
`501 NotImplemented` on a node without it; the console shows "not configured
on this node" instead of an error.

What an identity may do follows its permissions (`/admin/v1/auth/whoami`): screens it may
not read are not in the navigation and show a 403 screen when opened, mutations it may
not make are not offered (the server decides either way), and a console user without
roles lands on their account.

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
npm run format  # prettier (StudentHub's settings); format:check in CI
```

Tests render the whole app with a mocked `fetch` (`src/test/mockApi.ts`: route table,
`passwordWhoami()`, `ADMIN_TOKEN_WHOAMI`) and query by role and label.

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

StudentHub's feature-sliced layers; a layer imports only the layers below it, by name
(`shared/ui`, `entities/session`, …: tsconfig paths and a Vite alias), and a slice only
through its `index.ts`.

```
src/
  app/        providers (app.tsx: query client, tooltips, confirm, toaster, overflow hint),
              router (TanStack Router, permission guards, 404 / error screens),
              globals.css + shadcn.css, app-level tests
  pages/      one slice per screen: overview, buckets, bucket (+ object browser), search,
              users, account, access-keys, roles, audit, intents, encryption, cluster,
              backends, migrations, cache — each ui/<name>-page.tsx + index.ts
  widgets/    app-shell (sidebar, bottom navigation, account menu, nav model),
              account-settings (the /account panels)
  features/   sign-in (password / OIDC / admin token, the OIDC redirect),
              edit-quota (quota editor and usage)
  entities/   session (whoami, permission checks, sign out)
  shared/     api (client, auth token, endpoints, types), ui (the component library),
              lib (formatting, theme, motion, hooks), i18n (catalogues), config (brand,
              language and theme choices)
  test/       mocked admin API and test setup
```
