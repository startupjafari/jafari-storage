// The console's component library: StudentHub's shared/ui, ported 1:1 (markup, classes,
// sizes, states, motion), plus a few console pieces built from the same parts
// (data-display, query-state, toggle-switch, setting-row). Screens import from here.
export {
  CONTROL_SIZE,
  CONTROL_SIZES,
  CONTROL_SQUARE,
  FIELD_SIZE,
  AREA_SIZE,
  type ControlSize,
} from './control-size'
export { Button, buttonVariants } from './button'
export { Input } from './input'
export { SegmentedTabs, type SegmentedTabItem, type SegmentedTabsProps } from './segmented-tabs'
export { Label } from './label'
export {
  Card,
  CardHeader,
  CardFooter,
  CardTitle,
  CardAction,
  CardDescription,
  CardContent,
} from './card'
export { Badge, badgeVariants, type BadgeProps } from './badge'
export { Alert, AlertTitle, AlertDescription, alertVariants } from './alert'
export { Checkbox } from './checkbox'
export { Textarea } from './textarea'
export {
  AlertDialog,
  AlertDialogTrigger,
  AlertDialogContent,
  AlertDialogHeader,
  AlertDialogFooter,
  AlertDialogTitle,
  AlertDialogDescription,
  AlertDialogAction,
  AlertDialogCancel,
} from './alert-dialog'
export {
  Dialog,
  DialogTrigger,
  DialogClose,
  DialogOverlay,
  DialogContent,
  DialogHeader,
  DialogFooter,
  DialogTitle,
  DialogDescription,
} from './dialog'
export { ConfirmProvider, useConfirm, type ConfirmOptions } from './confirm-dialog'
export { PromptDialog } from './prompt-dialog'
export { ScrollRow, type ScrollRowProps } from './scroll-row'
export { RowContextMenu, type RowContextMenuItem } from './row-context-menu'
export { MenuSeparator, splitDanger } from './menu-separator'
export { AnchoredMenuLayer, captureAnchor, MENU_EXIT_MS, type MenuAnchor } from './anchored-menu'
export { Skeleton } from './skeleton'
export { OverflowHint } from './overflow-hint'
export { Avatar, AvatarImage, AvatarFallback } from './avatar'
export { EmptyState, type EmptyStateProps } from './empty-state'
export { MetricTile } from './metric-tile'
export { SectionPanel } from './section-panel'
export { FieldError } from './field-error'
export {
  Select,
  SelectGroup,
  SelectValue,
  SelectTrigger,
  SelectContent,
  SelectItem,
} from './select'
export { SelectClearButton, SelectClearSlot } from './select-clear-button'
export { Toaster } from './sonner'
export { Forbidden } from './forbidden'
export { StatusScreen, type StatusScreenProps } from './status-screen'
export { ErrorScreen } from './error-screen'
export { Flag, type FlagCode } from './flag'
export { MeshBrandPanel, type MeshBrandPanelProps } from './mesh-brand-panel'
export { AuthSplitLayout, type AuthSplitLayoutProps } from './auth-split-layout'
export { PageLoader, type PageLoaderProps } from './page-loader'
export { PageHeader, type PageHeaderProps } from './page-header'
export {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TablePagination,
  TableRow,
  TableScroll,
  TableSkeletonRows,
  TableText,
  TableEmpty,
  nextSort,
  pageItems,
  sortRows,
  useSortState,
  usePagedSort,
  useTableSort,
  type SortDirection,
  type SortState,
  type TableHeadProps,
  type TablePaginationProps,
  TableCursorPagination,
  useCursorPages,
  type TableCursorPaginationProps,
} from './table'
export { Modal, type ModalProps } from './modal'
export { Tabs, TabsList, TabsTrigger, TabsContent } from './tabs'
export { Progress, type ProgressProps } from './progress'
export { Tooltip, TooltipTrigger, TooltipContent, TooltipProvider } from './tooltip'
export {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuCheckboxItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuGroup,
  DropdownMenuSub,
  DropdownMenuSubTrigger,
  DropdownMenuSubContent,
} from './dropdown-menu'
export {
  Sheet,
  SheetTrigger,
  SheetClose,
  SheetContent,
  SheetHeader,
  SheetTitle,
  SheetDescription,
} from './sheet'
export {
  Breadcrumb,
  BreadcrumbList,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from './breadcrumb'
export { Popover, PopoverAnchor, PopoverClose, PopoverContent, PopoverTrigger } from './popover'
export { ToggleSwitch } from './toggle-switch'
export { SettingsSection, SettingRow } from './setting-row'
export { ErrorState, NotConfigured, QueryView } from './query-state'
export {
  useNow,
  RelativeTime,
  Bytes,
  Code,
  None,
  CopyButton,
  JsonBlock,
  Facts,
  Hint,
  Stat,
} from './data-display'
