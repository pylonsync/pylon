import { Lock } from "lucide-react";
import { EmptyState } from "@/components/empty-state";

/** Shown to a signed-in account that is not the owner. */
export function OwnerOnly({ email }: { email: string }) {
  return (
    <EmptyState
      icon={<Lock />}
      title="Only the owner can see bookings"
      description={`You are signed in as ${email || "this account"}. Set PYLON_OWNER_EMAIL=${
        email || "you@yourshop.com"
      } in .env, restart the server, and reload. Or sign in with the owner account.`}
      className="border border-dashed border-ink/40"
    />
  );
}
