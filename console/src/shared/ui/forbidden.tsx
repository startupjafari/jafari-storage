import { useI18n } from 'shared/i18n'
import { ShieldAlert } from 'lucide-react'
import { StatusScreen } from './status-screen'

// 403 screen (insufficient permissions for the role).
export function Forbidden() {
  const { t } = useI18n()
  return (
    <StatusScreen
      code="403"
      icon={ShieldAlert}
      title={t('ui.forbidden')}
      description={t('ui.forbiddenDesc')}
      showHome
      showBack
    />
  )
}
