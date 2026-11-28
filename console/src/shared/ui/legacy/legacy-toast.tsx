import { useMemo, type ReactNode } from 'react'
import { Toaster, toast } from 'sonner'
import { CircleCheck, Info, LoaderCircle, OctagonX, TriangleAlert } from 'lucide-react'
import { errorMessage } from 'shared/api/client'
import { useTheme } from 'shared/lib/theme'
import { translate } from 'shared/i18n'

interface ToastApi {
  success: (message: string, description?: string) => void
  /** An error with a translated lead ("Could not delete …", else a generic one); the server's message is the detail. */
  error: (error: unknown, prefix?: string) => void
  info: (message: string, description?: string) => void
}

/** Toasts (sonner) in StudentHub's style: popover surface, a status stripe on top. */
export function ToastProvider({ children }: { children: ReactNode }) {
  const { resolved } = useTheme()
  return (
    <>
      {children}
      <Toaster
        theme={resolved}
        position="bottom-right"
        closeButton
        swipeDirections={[]}
        icons={{
          success: <CircleCheck className="size-4 text-success" />,
          info: <Info className="size-4 text-info" />,
          warning: <TriangleAlert className="size-4 text-warning" />,
          error: <OctagonX className="size-4 text-destructive" />,
          loading: <LoaderCircle className="size-4 animate-spin" />,
        }}
        style={
          {
            '--normal-bg': 'var(--popover)',
            '--normal-text': 'var(--popover-foreground)',
            '--normal-border': 'var(--border)',
            '--border-radius': 'calc(var(--radius) * 1.4)',
          } as React.CSSProperties
        }
        toastOptions={{
          classNames: { toast: 'cn-toast font-sans', description: '!text-muted-foreground' },
        }}
      />
    </>
  )
}

export function useToast(): ToastApi {
  return useMemo<ToastApi>(
    () => ({
      success: (message, description) => void toast.success(message, { description }),
      info: (message, description) => void toast.info(message, { description }),
      error: (error, prefix) =>
        void (prefix
          ? toast.error(prefix, { description: errorMessage(error), duration: 8000 })
          : toast.error(translate('errors.generic'), {
              description: errorMessage(error),
              duration: 8000,
            })),
    }),
    [],
  )
}
