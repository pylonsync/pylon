import React from "react";
import type { Metadata, PageProps } from "@pylonsync/react";
import { BRAND } from "@/lib/brand";
import { RequestsView } from "./requests-view";

export const metadata: Metadata = {
  title: `Requests · ${BRAND.name}`,
  robots: "noindex",
};

/** `/`: the request queue. `?request=<id>` opens one request in a sheet. */
export default function RequestsPage({}: PageProps) {
  return <RequestsView />;
}
