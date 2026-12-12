import { type ClassValue, clsx } from "clsx";
import { twMerge } from "tailwind-merge";

// `cn` merges class names. clsx resolves conditional and array inputs, then
// tailwind-merge removes conflicting Tailwind utilities so the last one wins:
// `cn("px-2", "px-4")` is "px-4". Every component passes its `className`
// through this, so a caller can override a default style.
export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

// One fixed locale, so the server render and the browser print the same
// string and hydration matches.
const COUNT_FORMAT = new Intl.NumberFormat("en-US");

/** A count with thousands separators: 1284 → "1,284". */
export function formatCount(n: number): string {
  return COUNT_FORMAT.format(n);
}
