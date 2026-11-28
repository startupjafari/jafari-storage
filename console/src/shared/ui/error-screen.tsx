import { useI18n } from 'shared/i18n'
import { TriangleAlert } from 'lucide-react'
import { StatusScreen } from './status-screen'

// The one error boundary screen (StudentHub's ErrorScreen): the router renders it when a
// screen throws while rendering. The console has no error tracker, so the error's own
// message is the detail people can quote when they report it.
export function ErrorScreen({ error, reset }: { error: Error; reset: () => void }) {
  const { t } = useI18n()

  return (
    <StatusScreen
      icon={TriangleAlert}
      title={t('ui.error')}
      description={t('ui.errorDesc')}
      detail={error.message ? { label: t('ui.errorDetail'), value: error.message } : undefined}
      onRetry={reset}
      showHome
    />
  )
}
