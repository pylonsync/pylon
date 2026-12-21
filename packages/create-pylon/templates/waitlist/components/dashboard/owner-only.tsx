import { LockKeyhole } from "lucide-react";
import { EmptyState } from "@/components/empty-state";

/**
 * Shown to a signed-in person the `waitlistStats` function refused: not the
 * configured owner, or no PYLON_OWNER_EMAIL set. No signup data is fetched.
 */
export function OwnerOnly({ email }: { email: string }) {
  const shown = email || "you@yourbusiness.com";
  return (
    <EmptyState
      icon={<LockKeyhole />}
      title="Only the owner can see signups"
      description={`You are signed in as ${email || "this account"}. Set PYLON_OWNER_EMAIL=${shown} in .env, restart the server and reload. Or sign in with the owner account.`}
      className="border border-dashed py-14"
    />
  );
}
