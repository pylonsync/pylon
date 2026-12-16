import { Lock } from "lucide-react";
import { EmptyState } from "@/components/empty-state";

/** Shown to a signed-in account that is not the directory owner. */
export function OwnerOnly({ email }: { email: string }) {
  return (
    <EmptyState
      className="border"
      icon={<Lock />}
      title="Only the owner can see this dashboard"
      description={`You are signed in as ${email || "this account"}. To review submissions with this account, set PYLON_OWNER_EMAIL=${email || "you@yourdirectory.com"} in .env, restart the server, and reload. Or sign in with the owner account.`}
    />
  );
}
