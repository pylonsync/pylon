import React from "react";
import { Inbox, Settings, Users } from "lucide-react";

export interface NavEntry {
  href: string;
  label: string;
  icon: React.ReactNode;
}

/** The sidebar's links, top to bottom. Add a view here to put it in the nav. */
export const NAV: NavEntry[] = [
  { href: "/", label: "Requests", icon: <Inbox /> },
  { href: "/team", label: "Team", icon: <Users /> },
  { href: "/settings", label: "Settings", icon: <Settings /> },
];
