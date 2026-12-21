"use client";

import { useAuth } from "@pylonsync/client";
import { Button } from "@/components/ui/button";

export function SignOutAndRetry() {
  const { signOut } = useAuth();
  return (
    <Button
      className="mt-6"
      onClick={async () => {
        await signOut();
        window.location.assign("/login");
      }}
    >
      Sign in with a different email
    </Button>
  );
}
