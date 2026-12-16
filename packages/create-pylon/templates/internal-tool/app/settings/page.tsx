import React from "react";
import type { Metadata, PageProps } from "@pylonsync/react";
import { BRAND } from "@/lib/brand";
import { SettingsView } from "./settings-view";

export const metadata: Metadata = {
  title: `Settings · ${BRAND.name}`,
  robots: "noindex",
};

export default function SettingsPage({}: PageProps) {
  return <SettingsView />;
}
