import { describe, expect, it } from 'vitest'
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryHistory } from '@tanstack/react-router'
import { QueryClient } from '@tanstack/react-query'
import { App } from './app'
import { setToken } from 'shared/api/auth'
import { setLocale } from 'shared/i18n'
import { ADMIN_TOKEN_WHOAMI, INFO, apiError, mockApi, notImplemented } from '../test/mockApi'

function renderAt(path: string) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  const history = createMemoryHistory({ initialEntries: [`/console${path}`] })
  return render(<App queryClient={queryClient} history={history} />)
}

const now = new Date(Date.now() - 5 * 60 * 1000).toISOString()

const ACCOUNT_TOKEN = {
  kind: 'admin-token',
  username: null,
  displayName: null,
  createdAt: null,
  lastLoginAt: null,
  passwordChangedAt: null,
  canChangePassword: false,
  canEditProfile: false,
}

const BUCKETS = {
  'GET /admin/v1/info': INFO,
  'GET /admin/v1/buckets': {
    buckets: [
      {
        name: 'photos',
        tenantId: 'tn_default',
        versioning: 'enabled',
        region: 'kz-ala-1',
        createdAt: now,
      },
      {
        name: 'docs',
        tenantId: 'tn_default',
        versioning: 'unversioned',
        region: 'kz-ala-1',
        createdAt: now,
      },
    ],
  },
  'GET /admin/v1/usage': {
    tenants: [
      {
        scope: 'tenant',
        id: 'tn_default',
        objects: 22,
        bytes: 3072,
        deleteMarkers: 0,
        quota: null,
      },
    ],
    buckets: [
      {
        scope: 'bucket',
        id: 'b1',
        name: 'photos',
        tenantId: 'tn_default',
        objects: 21,
        bytes: 1536,
        deleteMarkers: 0,
        quota: { maxBytes: 4096, maxObjects: 25 },
      },
      {
        scope: 'bucket',
        id: 'b2',
        name: 'docs',
        tenantId: 'tn_default',
        objects: 1,
        bytes: 1536,
        deleteMarkers: 0,
        quota: null,
      },
    ],
  },
}

// Intl separates groups and units with no-break spaces.
const normalize = (text: string | null | undefined) => (text ?? '').replace(/[  ]/g, ' ')

describe('language switch', () => {
  it('switches the console to Russian and Kazakh, remembers it and sets <html lang>', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/cache': notImplemented(),
      'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI,
      'GET /admin/v1/account': ACCOUNT_TOKEN,
    })
    const user = userEvent.setup()
    renderAt('/account')
    await user.click(await screen.findByRole('button', { name: 'Preferences' }))
    const language = await screen.findByRole('combobox', { name: 'Language' })
    expect(language).toHaveTextContent('English')
    const choose = async (label: string, name: string) => {
      await user.click(screen.getByRole('combobox', { name: label }))
      await user.click(await screen.findByRole('option', { name }))
    }

    await choose('Language', 'Русский')
    expect(document.documentElement.lang).toBe('ru')
    expect(document.title).toBe('Консоль Jafari Storage')
    expect(window.localStorage.getItem('jafari.console.locale')).toBe('ru')
    const sidebar = screen.getByRole('navigation', { name: 'Основная навигация' })
    expect(within(sidebar).getByRole('link', { name: 'Бакеты' })).toBeInTheDocument()
    expect(
      screen.getByRole('button', { name: 'Меню аккаунта: Токен администратора' }),
    ).toBeInTheDocument()
    expect(screen.getByRole('combobox', { name: 'Тема' })).toBeInTheDocument()

    await choose('Язык', 'Қазақша')
    expect(document.documentElement.lang).toBe('kk')
    expect(document.title).toBe('Jafari Storage консолі')
    expect(window.localStorage.getItem('jafari.console.locale')).toBe('kk')
    expect(within(sidebar).getByRole('link', { name: 'Бакеттер' })).toBeInTheDocument()
    expect(screen.getByRole('combobox', { name: 'Тіл' })).toHaveTextContent('Қазақша')
    expect(screen.getByRole('combobox', { name: 'Тіл' })).toHaveAttribute('lang', 'kk')
  })

  it('switches the language from the account menu', async () => {
    setToken('t')
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/cache': notImplemented(),
      'GET /admin/v1/auth/whoami': ADMIN_TOKEN_WHOAMI,
    })
    const user = userEvent.setup()
    renderAt('/cache')
    await user.click(await screen.findByRole('button', { name: 'Account menu: Admin token' }))
    // The language list is a submenu: it opens to the side of its row (keyboard: → and ↓).
    const row = await screen.findByRole('menuitem', { name: /Language/ })
    row.focus()
    await user.keyboard('{ArrowRight}')
    const kazakh = await screen.findByRole('menuitemradio', { name: 'Қазақша' })
    kazakh.focus()
    await user.keyboard('{Enter}')
    expect(document.documentElement.lang).toBe('kk')
    expect(
      await screen.findByRole('heading', { name: 'Smart Cache', level: 1 }),
    ).toBeInTheDocument()
  })

  it('is on the sign-in page too', async () => {
    mockApi({ 'GET /admin/v1/info': apiError(401, 'Unauthorized', 'invalid token') })
    const user = userEvent.setup()
    renderAt('/')
    expect(await screen.findByLabelText('Admin token')).toBeInTheDocument()
    await user.click(screen.getByRole('combobox', { name: 'Language' }))
    await user.click(await screen.findByRole('option', { name: 'Русский' }))
    const input = screen.getByLabelText('Токен администратора')
    await user.type(input, 'wrong')
    await user.click(screen.getByRole('button', { name: 'Войти' }))
    expect(await screen.findByText('Этот токен не принят.')).toBeInTheDocument()
    expect(window.localStorage.getItem('jafari.console.locale')).toBe('ru')
  })
})

describe('screens in Russian and Kazakh', () => {
  it('renders the buckets page in Russian with plurals and Russian number formats', async () => {
    setLocale('ru', false)
    setToken('t')
    mockApi(BUCKETS)
    renderAt('/buckets')
    expect(await screen.findByRole('heading', { name: 'Бакеты', level: 1 })).toBeInTheDocument()
    const table = await screen.findByRole('table', { name: 'Все бакеты' })
    for (const header of [
      'Имя',
      'Тенант',
      'Версионирование',
      'Объекты',
      'Объём',
      'Квота',
      'Создан',
    ]) {
      expect(within(table).getByRole('columnheader', { name: header })).toBeInTheDocument()
    }
    expect(within(table).getByText('включено')).toBeInTheDocument()
    expect(within(table).getAllByText('1,5 КиБ')).toHaveLength(2)
    // "21 of 25 objects": 25 → «из 25 объектов».
    expect(
      await within(table).findByText(
        (_, el) => el?.tagName === 'SPAN' && normalize(el.textContent) === '21 из 25 объектов',
      ),
    ).toBeInTheDocument()
    expect(within(table).getAllByText('5 минут назад').length).toBeGreaterThan(0)
    expect(screen.getByRole('button', { name: 'Тенанты' })).toBeInTheDocument()
  })

  it('renders the buckets page in Kazakh', async () => {
    setLocale('kk', false)
    setToken('t')
    mockApi(BUCKETS)
    renderAt('/buckets')
    expect(await screen.findByRole('heading', { name: 'Бакеттер', level: 1 })).toBeInTheDocument()
    const table = await screen.findByRole('table', { name: 'Барлық бакеттер' })
    expect(within(table).getByRole('columnheader', { name: 'Атауы' })).toBeInTheDocument()
    expect(within(table).getByText('өшірулі')).toBeInTheDocument()
    expect(
      await within(table).findByText(
        (_, el) => el?.tagName === 'SPAN' && normalize(el.textContent) === '21 / 25 нысан',
      ),
    ).toBeInTheDocument()
    expect(within(table).getAllByText('5 минут бұрын').length).toBeGreaterThan(0)
  })

  it('shows a translated lead with the server’s own message as detail', async () => {
    setLocale('ru', false)
    setToken('t')
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/access-keys': apiError(500, 'InternalError', 'metadata store is locked'),
    })
    renderAt('/access-keys')
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('Не удалось загрузить данные')
    expect(alert).toHaveTextContent('metadata store is locked')
    expect(alert).toHaveTextContent('InternalError')
    expect(within(alert).getByRole('button', { name: 'Попробовать снова' })).toBeInTheDocument()
  })

  it('translates "the server could not be reached", which the console detects itself', async () => {
    setLocale('kk', false)
    setToken('t')
    mockApi({
      'GET /admin/v1/info': INFO,
      'GET /admin/v1/access-keys': () => {
        throw new TypeError('Failed to fetch')
      },
    })
    renderAt('/access-keys')
    const alert = await screen.findByRole('alert')
    expect(alert).toHaveTextContent('Деректерді жүктеу мүмкін болмады')
    expect(alert).toHaveTextContent('Серверге қосылу мүмкін болмады.')
  })
})
