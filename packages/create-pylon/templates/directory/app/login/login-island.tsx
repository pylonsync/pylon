"use client";

import { AuthForm } from "@/components/auth-form";

/** The sign-in form. After sign-in, a full load of /dashboard. */
export function LoginIsland() {
  return <AuthForm onSignedIn={() => window.location.assign("/dashboard")} />;
}
