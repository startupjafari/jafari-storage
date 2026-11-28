import { useCallback, useEffect } from 'react'
import { toast } from 'sonner'
import { ApiError, errorMessage, isForbidden } from 'shared/api/client'
import { useI18n } from 'shared/i18n'

/**
 * A server or technical error is a toast in the bottom-right corner, never a banner in the
 * flow (StudentHub DESIGN_SYSTEM §9, §10.3): a refused request, a network failure, anything
 * that is not about one field. A banner above a form pushes the fields away from the
 * pointer exactly when the person retries, and above the fold it is not seen at all.
 *
 * Field errors are never replaced by the toast: they live in the field's label row
 * (`FieldError`), and so does a server error about one field ("this name is taken").
 *
 * `id` is the form's own: a repeated failure updates the same toast instead of stacking.
 *
 * `show(error, lead?)` — a translated lead (the action that failed, else a generic one or
 * "not allowed" for a 403), the server's English message with its code as the detail
 * (console rule: server messages are not translated). `showText(text)` — a ready text.
 */
export function useErrorToast(id: string): {
  show: (error: unknown, lead?: string) => void
  showText: (text: string, description?: string) => void
} {
  const { t } = useI18n()

  const show = useCallback(
    (e: unknown, lead?: string) => {
      const code = e instanceof ApiError && e.status > 0 ? ` (${e.code})` : ''
      const title = lead ?? (isForbidden(e) ? t('states.forbidden') : t('errors.generic'))
      toast.error(title, { id, description: `${errorMessage(e)}${code}` })
    },
    [id, t],
  )

  const showText = useCallback(
    (text: string, description?: string) => {
      toast.error(text, { id, description })
    },
    [id],
  )

  // The toast lives as long as the form: closing the window takes its error away too.
  // It must not be dismissed before a retry — sonner removes a dismissed toast 200 ms
  // later, and an answer arriving in that window would update a toast that is going away.
  useEffect(
    () => () => {
      toast.dismiss(id)
    },
    [id],
  )

  return { show, showText }
}
