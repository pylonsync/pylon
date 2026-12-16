import {
  CreditCard,
  FolderKanban,
  LayoutGrid,
  Settings,
  Users,
  type LucideIcon,
} from "lucide-react";

export type NavKey = "overview" | "projects" | "members" | "billing" | "settings";

export interface NavItem {
  key: NavKey;
  label: string;
  href: string;
  icon: LucideIcon;
  /** "workspace" items show in the lower group of the sidebar. */
  group?: "workspace";
}

// One table drives the sidebar and the layout's page title, so the two
// cannot drift.
export const NAV: NavItem[] = [
  { key: "overview", label: "Overview", href: "/dashboard", icon: LayoutGrid },
  { key: "projects", label: "Projects", href: "/dashboard/projects", icon: FolderKanban },
  { key: "members", label: "Members", href: "/dashboard/members", icon: Users, group: "workspace" },
  { key: "billing", label: "Billing", href: "/dashboard/billing", icon: CreditCard, group: "workspace" },
  { key: "settings", label: "Settings", href: "/dashboard/settings", icon: Settings, group: "workspace" },
];

/** The nav item a path belongs to. The longest matching href wins. */
export function navFor(path: string): NavItem {
  return (
    NAV.filter((n) => path === n.href || path.startsWith(`${n.href}/`)).sort(
      (a, b) => b.href.length - a.href.length,
    )[0] ?? NAV[0]
  );
}

/** A project in the sidebar's "Active projects" list. */
export interface ShellProject {
  id: string;
  orgId: string;
  name: string;
  status?: string;
}
