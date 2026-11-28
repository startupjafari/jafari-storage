/** The bucket page's settings tabs; the objects tab is the page without `tab`. */
export const BUCKET_TABS = ['quota', 'residency', 'lifecycle'] as const
export type BucketTab = (typeof BUCKET_TABS)[number]

/** The bucket page's address: the tab, the browsed folder and the open object. */
export interface BucketSearch {
  /** Settings tab; absent on the objects tab. */
  tab?: BucketTab
  /** The folder the object browser shows. */
  prefix?: string
  /** The object whose details are open (a sheet over the browser). */
  key?: string
}

const text = (v: unknown): string | undefined => (typeof v === 'string' && v ? v : undefined)

/** Search params of `/buckets/$bucket`; an unknown tab falls back to the objects tab. */
export function validateBucketSearch(search: Record<string, unknown>): BucketSearch {
  return {
    tab: BUCKET_TABS.find((t) => t === search.tab),
    prefix: text(search.prefix),
    key: text(search.key),
  }
}
