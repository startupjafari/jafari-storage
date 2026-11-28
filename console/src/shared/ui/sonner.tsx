import { useTheme } from 'shared/lib/theme'
import { Toaster as Sonner, type ToasterProps } from 'sonner'
import {
  CircleCheckIcon,
  InfoIcon,
  TriangleAlertIcon,
  OctagonXIcon,
  Loader2Icon,
} from 'lucide-react'

const Toaster = ({ ...props }: ToasterProps) => {
  const { choice: theme } = useTheme()

  return (
    <Sonner
      theme={theme as ToasterProps['theme']}
      className="toaster group"
      // Нажатие на тост не должно его шевелить. Смахивание sonner начинает прямо на
      // pointerdown и дальше сажает плашку на transform от указателя — мышью тост
      // таскался за курсором. Пустой список направлений оставляет смещение нулевым:
      // плашка стоит на месте, порог закрытия не набирается.
      //
      // Побочное следствие: смахиванием тост больше не закрыть. Он и так уходит сам
      // через четыре секунды, а крестика у него никогда и не было.
      swipeDirections={[]}
      icons={{
        success: <CircleCheckIcon className="size-4" />,
        info: <InfoIcon className="size-4" />,
        warning: <TriangleAlertIcon className="size-4" />,
        error: <OctagonXIcon className="size-4" />,
        loading: <Loader2Icon className="size-4 animate-spin" />,
      }}
      style={
        {
          '--normal-bg': 'var(--popover)',
          '--normal-text': 'var(--popover-foreground)',
          '--normal-border': 'var(--border)',
          '--border-radius': 'var(--radius)',
        } as React.CSSProperties
      }
      toastOptions={{
        classNames: {
          toast: 'cn-toast',
        },
      }}
      {...props}
    />
  )
}

export { Toaster }
