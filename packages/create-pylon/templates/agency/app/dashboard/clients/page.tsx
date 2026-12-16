import type { Metadata, PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { StudioApp } from "../studio-app";
import { useSignedInEmail } from "../signed-in-email";

export const metadata: Metadata = {
  title: `Clients, ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/clients/page.tsx` → `/dashboard/clients`. The studio's contacts.
// Signed-out visitors go to /login.
export default function ClientsPage(props: PageProps) {
  const email = useSignedInEmail(props);
  if (email === null) return null;
  return <StudioApp section="clients" email={email} />;
}
