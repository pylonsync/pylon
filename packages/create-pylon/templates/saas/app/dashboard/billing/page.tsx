import { use } from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { isActiveSubscription, type Subscription } from "@/lib/workspace";
import { BillingView } from "../billing-view";

export const metadata: Metadata = {
  title: "Billing — Acme",
  robots: "noindex",
};

// `/dashboard/billing`: the active workspace's plan, and Stripe checkout and
// portal. The StripeSubscription row is resolved on the server (the
// @pylonsync/stripe read policy scopes it to the active workspace), so the
// plan paints with no flash. Auth gate and shell chrome come from the
// dashboard layout.
export default function BillingPage({ auth, response, serverData }: PageProps) {
  if (!auth.tenant_id) {
    response.redirect("/dashboard");
    return null;
  }
  const subs = use(serverData.list<Subscription>("StripeSubscription"));
  const subscription =
    subs.find((s) => s.referenceId === auth.tenant_id && isActiveSubscription(s)) ?? subs[0] ?? null;
  return <BillingView tenantId={auth.tenant_id} role={auth.roles?.[0] ?? ""} subscription={subscription} />;
}
