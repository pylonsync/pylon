import type { Metadata, PageProps } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { StudioApp } from "./studio-app";
import { useSignedInEmail } from "./signed-in-email";

export const metadata: Metadata = {
  title: `Pipeline, ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/dashboard/page.tsx` → `/dashboard`. Leads from the contact form and the open-slot count.
// Signed-out visitors go to /login.
export default function PipelinePage(props: PageProps) {
  const email = useSignedInEmail(props);
  if (email === null) return null;
  return <StudioApp section="pipeline" email={email} />;
}
