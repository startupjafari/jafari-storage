import { useId, useRef, useState, type ReactNode } from 'react'
import { Button } from './button'
import { Input } from './input'
import { Label } from './label'
import {
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogRoot,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogRoot,
} from './legacy-dialog-primitives'
import { useI18n } from 'shared/i18n'

interface ModalProps {
  title: string
  description?: ReactNode
  onClose: () => void
  children: ReactNode
  footer?: ReactNode
  wide?: boolean
}

/**
 * A modal window, mounted while open: title, close button, scrolling body,
 * optional footer. Focus moves in, Escape closes, Tab stays inside (Radix).
 */
export function Modal({ title, description, onClose, children, footer, wide }: ModalProps) {
  return (
    <DialogRoot open onOpenChange={(open) => !open && onClose()}>
      <DialogContent title={title} description={description} size={wide ? 'lg' : 'md'}>
        <DialogBody>{children}</DialogBody>
        {footer && <DialogFooter>{footer}</DialogFooter>}
      </DialogContent>
    </DialogRoot>
  )
}

interface ConfirmProps {
  title: string
  children: ReactNode
  confirmLabel: string
  danger?: boolean
  busy?: boolean
  /** The user must type this text to enable the confirm button. */
  typeToConfirm?: string
  onConfirm: () => void
  onCancel: () => void
}

/** Confirmation of an action; `danger` for the irreversible ones (red button, a verb as label). */
export function ConfirmDialog({
  title,
  children,
  confirmLabel,
  danger,
  busy,
  typeToConfirm,
  onConfirm,
  onCancel,
}: ConfirmProps) {
  const { t, rich } = useI18n()
  const [typed, setTyped] = useState('')
  const inputId = useId()
  const confirmRef = useRef<HTMLButtonElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const blocked = typeToConfirm !== undefined && typed !== typeToConfirm
  return (
    <AlertDialogRoot open onOpenChange={(open) => !open && !busy && onCancel()}>
      <AlertDialogContent
        title={title}
        onOpenAutoFocus={(e) => {
          // Irreversible actions start on Cancel (Radix's default for alert
          // dialogs); the others on the confirm button; typed ones in the field.
          if (danger && typeToConfirm === undefined) return
          e.preventDefault()
          ;(typeToConfirm !== undefined ? inputRef.current : confirmRef.current)?.focus()
        }}
      >
        <AlertDialogDescription asChild>
          <div className="space-y-3 text-sm leading-relaxed text-muted-foreground [&_code]:text-foreground">
            {children}
          </div>
        </AlertDialogDescription>
        {typeToConfirm !== undefined && (
          <div className="flex flex-col gap-2">
            <Label htmlFor={inputId} className="block leading-snug">
              {rich('common.typeToConfirm', {
                text: typeToConfirm,
                code: (chunks) => (
                  <code className="rounded bg-muted px-1 py-0.5 font-mono text-xs break-all">
                    {chunks}
                  </code>
                ),
              })}
            </Label>
            <Input
              ref={inputRef}
              id={inputId}
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              autoComplete="off"
              spellCheck={false}
            />
          </div>
        )}
        <div className="flex flex-col-reverse gap-2 pt-1 sm:flex-row sm:items-center sm:justify-between">
          <AlertDialogCancel asChild>
            <Button variant="outline" disabled={busy}>
              {t('common.cancel')}
            </Button>
          </AlertDialogCancel>
          <Button
            ref={confirmRef}
            variant={danger ? 'destructive' : 'default'}
            onClick={onConfirm}
            disabled={blocked}
            loading={busy}
          >
            {confirmLabel}
          </Button>
        </div>
      </AlertDialogContent>
    </AlertDialogRoot>
  )
}
