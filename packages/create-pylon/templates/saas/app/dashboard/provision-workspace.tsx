"use client";

import { useEffect, useState } from "react";
import { listOrgs } from "@pylonsync/client";
import { db } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";

// Org-less safety net. A new account goes through /onboarding, so this only
// renders when a user lost their active workspace (left or deleted their last
// org, or the wizard was abandoned before step 1). Re-select an existing org
// if one turned up; otherwise send them to the wizard to create one.
export function ProvisionWorkspace() {
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const orgs = await listOrgs();
        if (orgs.length === 0) {
          if (!cancelled) window.location.assign("/onboarding");
          return;
        }
        await db.sync.selectOrg(orgs[0].id);
        if (!cancelled) window.location.reload();
      } catch (err) {
        if (!cancelled) {
          setError(
            err instanceof Error
              ? err.message
              : "The workspace did not open.",
          );
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  async function signOut() {
    await db.sync.signOut();
    window.location.assign("/login");
  }

  return (
    <div className="flex min-h-svh flex-col items-center justify-center gap-4 bg-muted/40 px-6 text-center">
      {error ? (
        <>
          <p role="alert" className="max-w-sm text-sm text-destructive">
            {error}
          </p>
          <Button onClick={() => window.location.reload()}>Try again</Button>
        </>
      ) : (
        <>
          <Spinner className="size-5 text-muted-foreground" />
          <p className="text-sm text-muted-foreground">Opening your workspace…</p>
        </>
      )}
      <Button variant="link" size="sm" className="text-muted-foreground" onClick={() => void signOut()}>
        Wrong account? Sign out
      </Button>
    </div>
  );
}
