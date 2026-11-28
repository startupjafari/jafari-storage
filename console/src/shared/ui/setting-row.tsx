import type { ReactNode } from 'react'
import type { LucideIcon } from 'lucide-react'
import { Card, CardContent, CardHeader, CardTitle } from './card'

// StudentHub's settings panel (DESIGN_SYSTEM §10.6, widgets/account-settings: `SectionCard`
// and `SettingRow`), lifted into shared/ui for the account settings and the settings-like
// panels of the console screens. One Card per section; inside it rows separated by lines,
// the name and its explanation on the left, the control on the right. A card per setting
// is not the system's language.

export function SettingsSection({
  icon: Icon,
  title,
  desc,
  children,
}: {
  icon: LucideIcon
  title: string
  desc: string
  children: ReactNode
}) {
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Icon className="size-5 text-primary" aria-hidden />
          {title}
        </CardTitle>
        <p className="text-sm text-muted-foreground">{desc}</p>
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  )
}

export function SettingRow({
  title,
  desc,
  children,
}: {
  title: string
  desc?: ReactNode
  children: ReactNode
}) {
  return (
    <div className="flex items-center gap-4 border-b border-border py-3.5 last:border-b-0">
      <div className="min-w-0 flex-1">
        <p className="text-sm font-medium">{title}</p>
        {desc && <p className="text-xs text-muted-foreground">{desc}</p>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}
