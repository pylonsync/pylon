import type { ReactNode } from "react";
import { ArrowLeftRight, Boxes, UserPlus } from "lucide-react";

export interface NavEntry {
  href: string;
  label: string;
  icon: ReactNode;
}

/** The sidebar's links, top to bottom. Add a view here to put it in the nav. */
export const NAV: NavEntry[] = [
  { href: "/", label: "Products", icon: <Boxes /> },
  { href: "/movements", label: "Movements", icon: <ArrowLeftRight /> },
  { href: "/team", label: "Team", icon: <UserPlus /> },
];
