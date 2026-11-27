// One size scale for every control (StudentHub control-size.ts): a button, a
// field and a select of the same size line up without height classes.
// Heights: sm 2rem · md 2.25rem · lg 2.5rem · xl 2.75rem.
export type ControlSize = 'sm' | 'md' | 'lg' | 'xl';

export const CONTROL_SIZE: Record<ControlSize, string> = {
  sm: "h-8 gap-1.5 px-3 text-[0.8rem] [&_svg:not([class*='size-'])]:size-3.5",
  md: "h-9 gap-2 px-3.5 text-sm [&_svg:not([class*='size-'])]:size-4",
  lg: "h-10 gap-2 px-4 text-sm [&_svg:not([class*='size-'])]:size-4",
  xl: "h-11 gap-2 px-5 text-base [&_svg:not([class*='size-'])]:size-4",
};

export const CONTROL_SQUARE: Record<ControlSize, string> = {
  sm: "size-8 gap-0 px-0 [&_svg:not([class*='size-'])]:size-4",
  md: "size-9 gap-0 px-0 [&_svg:not([class*='size-'])]:size-4",
  lg: "size-10 gap-0 px-0 [&_svg:not([class*='size-'])]:size-4",
  xl: "size-11 gap-0 px-0 [&_svg:not([class*='size-'])]:size-5",
};

export const FIELD_SIZE: Record<ControlSize, string> = {
  sm: 'h-8 px-3 text-sm',
  md: 'h-9 px-3 text-sm',
  lg: 'h-10 px-3.5 text-base md:text-sm',
  xl: 'h-11 px-3.5 text-base md:text-sm',
};
