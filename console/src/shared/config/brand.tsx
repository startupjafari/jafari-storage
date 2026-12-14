import logoUrl from '../../assets/logo.svg'
import { cn } from '../lib/utils'

// The product mark wherever StudentHub shows its own logo: the sidebar header, the status
// screens and the sign-in panel. One place, so the console never shows two different marks.
export const BRAND_NAME = 'Jafari Storage'

/**
 * The product logo (assets/brand/logo.svg: three stacked layers, the top one blue, on the
 * dark tile shared with Jafari Terminal), the same picture as the favicon. Decorative: the
 * product name is always written next to it.
 */
export function BrandMark({ className }: { className?: string }) {
  return (
    <img
      src={logoUrl}
      alt=""
      aria-hidden
      draggable={false}
      className={cn('size-9 shrink-0 select-none', className)}
    />
  )
}
