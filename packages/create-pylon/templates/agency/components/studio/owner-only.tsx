import { Lock } from "lucide-react";
import { EmptyState } from "@/components/empty-state";

/** Shown to a signed-in account that is not the studio owner. */
export function OwnerOnly({ email }: { email: string }) {
  return (
    <EmptyState
      className="border"
      icon={<Lock />}
      title="Only the studio owner can see the back office"
      description={`You are signed in as ${email || "this account"}. To use this account, set PYLON_OWNER_EMAIL=${email || "you@studio.com"} in .env, restart the server, and reload. Or sign in with the owner account.`}
    />
  );
}
