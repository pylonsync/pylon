import type { ComponentType } from "react";
import { Compass, House } from "lucide-react";

export interface NavLink {
  label: string;
  href: string;
  icon: ComponentType<{ className?: string; strokeWidth?: number }>;
}

/** The links in the sidebar and the phone tab bar. Create and Profile follow them. */
export const NAV: NavLink[] = [
  { label: "Home", href: "/", icon: House },
  { label: "Explore", href: "/explore", icon: Compass },
];

/** True when `href` is the page at `pathname`. */
export function isCurrent(href: string, pathname: string): boolean {
  return href === "/" ? pathname === "/" : pathname === href || pathname.startsWith(`${href}/`);
}
