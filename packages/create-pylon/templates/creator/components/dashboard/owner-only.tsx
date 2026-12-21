import { Lock } from "lucide-react";
import { EmptyState } from "@/components/empty-state";

/** Shown to a signed-in account that is not the newsletter owner. */
export function OwnerOnly({ email }: { email: string }) {
  return (
    <EmptyState
      className="border"
      icon={<Lock />}
      title="Only the owner can see this dashboard"
      description={`You are signed in as ${email || "this account"}. To see subscribers with this account, set PYLON_OWNER_EMAIL=${email || "you@yoursite.com"} in .env, restart the server, and reload. Or sign in with the owner account.`}
    />
  );
}
