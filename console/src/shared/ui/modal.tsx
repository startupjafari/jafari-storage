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

// Высота окна. Ширина от содержимого не зависит никогда (`w-` + `max-w-`), а высота по
// умолчанию — зависит, и это верно для окна с одной формой: пустое место под тремя полями
// не нужно. Но окно, содержимое которого переключают на месте (вкладки, шаги), от этого
// скачет: список друзей упирается в 90vh, четыре исходящие заявки дают вдвое меньше, и при
// переключении вкладки окно меняет размер и, поскольку центрировано, ещё и уезжает под
// курсором. Таким окнам нужна `stable`.
//
// Значение — не «всегда 90vh»: на высоком мониторе это окно во весь экран с четырьмя
// строками внутри. Потолок в 36rem совпадает с шириной `lg` (`max-w-xl`) — окно выходит
// квадратным, и высота остаётся осмысленной на любом экране. `min()` отдаёт 90vh там, где
// экран ниже потолка.
// `tall` — для окна-рабочего места с перепиской (обращение поддержки): лента сообщений
// должна занимать экран, а не четыре строки между сводкой и полем ответа.
const HEIGHT = {
  auto: '',
  stable: 'h-[min(90vh,36rem)]',
  tall: 'h-[min(90vh,56rem)]',
} as const

/** Открыт ли поверх окна оверлей приложения вне диалогов (меню сообщения и т. п.). */
function overlayAbove(): boolean {
  return Array.from(document.querySelectorAll('[data-overlay]')).some(
    (el) => !el.closest('[role="dialog"]'),
  )
}

export interface ModalProps {
  onClose: () => void
  /** Заголовок в шапке окна. Если не задан — sr-only (для a11y), в шапке только крестик. */
  title?: ReactNode
  /** Кнопка «назад» слева от заголовка (шаговые сценарии). Не показывать на первом шаге. */
  onBack?: () => void
  backLabel?: string
  /**
   * Действие в шапке справа от заголовка, перед крестиком: меню «…» окна отправки вложений.
   * Отдельным слотом, а не внутри `title`: заголовок обрезается по `truncate`, и вложенная в
   * него кнопка уезжала бы вместе с длинным текстом.
   */
  headerAction?: ReactNode
  size?: keyof typeof SIZE
  /**
   * Высота окна: `auto` (по умолчанию) — по содержимому, до `max-h-[90vh]`; `stable` —
   * фиксированная, чтобы окно не меняло размер при смене содержимого. `stable` нужен там,
   * где содержимое переключают внутри окна: вкладки, шаги мастера.
   */
  height?: keyof typeof HEIGHT
  children: ReactNode
  className?: string
  /**
   * Классы тела окна. По умолчанию — прокручиваемая колонка с отступом `p-5`.
   * Нужен, когда содержимое рисует свои отступы и скролл само (панель, таблица во всю ширину):
   * `bodyClassName="overflow-hidden p-0"`.
   */
  bodyClassName?: string
  /**
   * Своя шапка вместо стандартной: окно рисует её само (пересылка в духе Telegram —
   * крестик слева, действие справа). Заголовок остаётся для читалки, скрытым.
   */
  header?: boolean
}

// Единая оболочка модального окна на Radix Dialog: [← (опц.)] Заголовок … [крестик].
// Один выход из окна — крестик; стрелка «назад» только для навигации по шагам.
// Фокус-трап, ESC/клик по фону, скролл длинного контента внутри.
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
  // Системная «назад» на Android закрывает окно, а не приложение.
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
          // Меню сообщения и другие оверлеи приложения (`data-overlay`) открываются поверх
          // окна порталом в body — для Radix это «снаружи». Нажатие в них и Escape, который
          // они гасят сами, не должны закрывать окно под ними.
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
