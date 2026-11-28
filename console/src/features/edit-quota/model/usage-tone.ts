/** Fill of a "used" share (disk, quota, pressure): calm below 75 %, warning from 75 %, alarm from 90 %. */
export function usageTone(pct: number | null): string {
  if (pct === null) return 'bg-muted-foreground/40'
  if (pct >= 90) return 'bg-destructive'
  if (pct >= 75) return 'bg-warning'
  return 'bg-primary'
}
