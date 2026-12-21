import type { ComponentType } from "react";
import { FileText, Inbox, LayoutGrid, Users } from "lucide-react";

export type Section = "pipeline" | "work" | "clients" | "invoices";

export interface NavItem {
  section: Section;
  label: string;
  href: string;
  icon: ComponentType<{ className?: string }>;
}

/** The back-office pages, in sidebar order. */
export const NAV: NavItem[] = [
  { section: "pipeline", label: "Pipeline", href: "/dashboard", icon: Inbox },
  { section: "work", label: "Work", href: "/dashboard/work", icon: LayoutGrid },
  { section: "clients", label: "Clients", href: "/dashboard/clients", icon: Users },
  { section: "invoices", label: "Invoices", href: "/dashboard/invoices", icon: FileText },
];
