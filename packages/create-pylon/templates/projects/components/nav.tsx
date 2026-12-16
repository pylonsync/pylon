import type { ReactNode } from "react";
import { FolderKanban, UserPlus, Users } from "lucide-react";

export interface NavEntry {
  href: string;
  label: string;
  icon: ReactNode;
}

/** The sidebar's links, top to bottom. Add a view here to put it in the nav. */
export const NAV: NavEntry[] = [
  { href: "/", label: "Projects", icon: <FolderKanban /> },
  { href: "/clients", label: "Clients", icon: <Users /> },
  { href: "/team", label: "Team", icon: <UserPlus /> },
];
