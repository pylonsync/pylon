import type { Metadata, PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { StudioApp } from "../studio-app";
import { useSignedInEmail } from "../signed-in-email";

export const metadata: Metadata = {
  title: `Invoices, ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/invoices/page.tsx` → `/dashboard/invoices`. Billing.
// Signed-out visitors go to /login.
export default function InvoicesPage(props: PageProps) {
  const email = useSignedInEmail(props);
  if (email === null) return null;
  return <StudioApp section="invoices" email={email} />;
}
