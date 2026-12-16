import { Lock, TriangleAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";
import { PageHeader } from "./page-header";

/**
 * The back office when the account cannot use it: not the owner, or the
 * access check failed. It keeps the sidebar button and a sign-out button, so
 * the visitor can change accounts at every width.
 */
export function AccessProblem({
  problem,
  email,
  onSignOut,
}: {
  problem: { kind: "denied" } | { kind: "error"; message: string };
  email: string;
  onSignOut: () => void;
}) {
  const signOut = (
    <Button variant="outline" onClick={onSignOut}>
      Sign out
    </Button>
  );
  return (
    <>
      <PageHeader title="Back office" description={email ? `Signed in as ${email}.` : "Signed in."} />
      <div className="p-4 md:p-8">
        {problem.kind === "denied" ? (
          <EmptyState
            className="border"
            icon={<Lock />}
            title="Only the studio owner can see the back office"
            description={`To use this account, set PYLON_OWNER_EMAIL=${email || "you@studio.com"} in .env, restart the server, and reload. Or sign out and sign in with the owner account.`}
            action={signOut}
          />
        ) : (
          <EmptyState
            className="border"
            icon={<TriangleAlert />}
            title="The back office did not load"
            description={problem.message}
            action={signOut}
          />
        )}
      </div>
    </>
  );
}
