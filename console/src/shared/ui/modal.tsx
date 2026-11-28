import type { ReactNode } from 'react'
import { Dialog as DialogPrimitive } from 'radix-ui'
import { useI18n } from 'shared/i18n'
import { ArrowLeft, X } from 'lucide-react'
import { cn } from '../lib/utils'
import { useBackClose } from '../lib/use-back-close'
import { modalOriginRef } from '../lib/modal-origin'

const SIZE = {
  md: 'max-w-md',
  lg: 'max-w-xl',
  xl: 'max-w-2xl',
  '2xl': 'max-w-3xl',
  '3xl': 'max-w-4xl',
} as const

// Window height. Width never depends on the content (`w-` + `max-w-`), but height by
// default does, and that is right for a window with a single form: empty space under three fields
// isn't needed. But a window whose content is switched in place (tabs, steps) jumps because
// of this: a friends list hits 90vh, four outgoing requests give half of that, and when
// switching tabs the window changes size and, being centered, also moves out from under
// the cursor. Such windows need `stable`.
//
// The value isn't "always 90vh": on a tall monitor that is a full-screen window with four
// rows inside. The 36rem ceiling matches the `lg` width (`max-w-xl`) — the window comes out
// square, and the height stays sensible on any screen. `min()` gives 90vh where
// the screen is below the ceiling.
// `tall` — for a workspace window with a conversation (a support request): the message feed
// should take the screen, not four rows between the summary and the reply field.
const HEIGHT = {
  auto: '',
  stable: 'h-[min(90vh,36rem)]',
  tall: 'h-[min(90vh,56rem)]',
} as const

/** Whether an app overlay outside dialogs (message menu, etc.) is open over the window. */
function overlayAbove(): boolean {
  return Array.from(document.querySelectorAll('[data-overlay]')).some(
    (el) => !el.closest('[role="dialog"]'),
  )
}

export interface ModalProps {
  onClose: () => void
  /** Title in the window header. If not set — sr-only (for a11y), the header has only the cross. */
  title?: ReactNode
  /** "Back" button to the left of the title (step flows). Don't show on the first step. */
  onBack?: () => void
  backLabel?: string
  /**
   * An action in the header to the right of the title, before the cross: the "…" menu of the
   * attachments window. A separate slot, not inside `title`: the title is cut off by `truncate`,
   * and a button nested in it would be carried away with a long text.
   */
  headerAction?: ReactNode
  size?: keyof typeof SIZE
  /**
   * Window height: `auto` (default) — by content, up to `max-h-[90vh]`; `stable` —
   * fixed, so the window doesn't change size when the content changes. `stable` is needed where
   * the content is switched inside the window: tabs, wizard steps.
   */
  height?: keyof typeof HEIGHT
  children: ReactNode
  className?: string
  /**
   * Window body classes. By default — a scrollable column with `p-5` padding.
   * Needed when the content draws its own padding and scroll (a panel, a full-width table):
   * `bodyClassName="overflow-hidden p-0"`.
   */
  bodyClassName?: string
  /**
   * A custom header instead of the standard one: the window draws it itself (a forward-style flow
   * like Telegram's — cross on the left, action on the right). The title stays for screen readers,
   * hidden.
   */
  header?: boolean
}

// A unified modal window shell on Radix Dialog: [← (opt.)] Title … [cross].
// One way out of the window — the cross; the "back" arrow is only for step navigation.
// Focus trap, ESC/click on the backdrop, long content scrolls inside.
export function Modal({
  onClose,
  title,
  onBack,
  backLabel,
  headerAction,
  size = 'xl',
  height = 'auto',
  children,
  className,
  bodyClassName,
  header = true,
}: ModalProps) {
  const { t } = useI18n()
  // The system "back" on Android closes the window, not the app.
  useBackClose(onClose)

  return (
    <DialogPrimitive.Root
      open
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
    >
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-[100] bg-overlay/50 backdrop-blur-sm data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:duration-(--motion-modal) data-[state=open]:fade-in-0" />
        <DialogPrimitive.Content
          ref={modalOriginRef<HTMLDivElement>()}
          aria-describedby={undefined}
          // A message menu and other app overlays (`data-overlay`) open over the
          // window via a portal into body — for Radix that is "outside". A press inside them and
          // Escape, which they handle themselves, must not close the window beneath them.
          onInteractOutside={(e) => {
            if ((e.target as Element | null)?.closest?.('[data-overlay]')) e.preventDefault()
          }}
          onEscapeKeyDown={(e) => {
            if (overlayAbove()) e.preventDefault()
          }}
          className={cn(
            'fixed top-1/2 left-1/2 z-[100] flex max-h-[90vh] w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-2xl border border-border bg-card data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:duration-(--motion-modal) data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95',
            SIZE[size],
            HEIGHT[height],
            className,
          )}
        >
          {!header && (
            <DialogPrimitive.Title className="sr-only">
              {title ?? t('ui.close')}
            </DialogPrimitive.Title>
          )}
          {header && (
            <div className="flex items-center gap-2 border-b border-border px-4 py-3">
              <div className="flex min-w-0 flex-1 items-center gap-2">
                {onBack && (
                  <button
                    type="button"
                    onClick={onBack}
                    aria-label={backLabel ?? t('ui.close')}
                    className="flex size-8 shrink-0 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
                  >
                    <ArrowLeft className="size-5" aria-hidden />
                  </button>
                )}
                <DialogPrimitive.Title
                  className={cn('min-w-0 truncate text-base font-semibold', !title && 'sr-only')}
                >
                  {title ?? t('ui.close')}
                </DialogPrimitive.Title>
              </div>
              {headerAction}
              <DialogPrimitive.Close
                aria-label={t('ui.close')}
                className="flex size-8 shrink-0 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
              >
                <X className="size-4" aria-hidden />
              </DialogPrimitive.Close>
            </div>
          )}
          <div className={cn('flex min-h-0 flex-1 flex-col overflow-y-auto p-5', bodyClassName)}>
            {children}
          </div>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
