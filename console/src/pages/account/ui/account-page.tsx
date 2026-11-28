import { useI18n } from 'shared/i18n'
import { PageHeader } from 'shared/ui'
import { AccountSettingsPanels } from 'widgets/account-settings'

// /account: the header and the account settings panels (StudentHub's /settings view).
export function AccountPage() {
  const { t } = useI18n()
  return (
    <div className="flex w-full flex-1 flex-col gap-4">
      <PageHeader title={t('account.title')} subtitle={t('account.subtitle')} />
      <AccountSettingsPanels />
    </div>
  )
}
