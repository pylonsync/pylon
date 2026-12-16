import React from "react";
import type { Metadata, PageProps } from "@pylonsync/react";
import { BRAND } from "@/lib/brand";
import { TeamView } from "./team-view";

export const metadata: Metadata = {
  title: `Team · ${BRAND.name}`,
  robots: "noindex",
};

export default function TeamPage({}: PageProps) {
  return <TeamView />;
}
