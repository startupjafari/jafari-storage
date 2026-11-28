import { useI18n } from 'shared/i18n'
import { AccountSettingsPanels } from 'widgets/account-settings'

// /account: the account settings panels with the account summary on top. No page header:
// the summary already says whose account this is; the heading stays for screen readers.
export function AccountPage() {
  const { t } = useI18n()
  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <h1 className="sr-only">{t('account.title')}</h1>
      <AccountSettingsPanels />
    </div>
  )
}
