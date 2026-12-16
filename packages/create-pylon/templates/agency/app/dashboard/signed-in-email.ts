import { use } from "react";
import type { PageProps } from "@pylonsync/react";

/**
 * The signed-in account's email, for a back-office page. Anonymous visitors
 * and guest sessions get a redirect to /login and `null`.
 *
 * This is the auth gate only. The owner gate lives in the owner-only
 * functions (`inquiriesForOwner` and the rest), which compare the caller to
 * `ctx.env.PYLON_OWNER_EMAIL`. An SSR page cannot read arbitrary env vars.
 */
export function useSignedInEmail({ auth, response, serverData }: PageProps): string | null {
  if (!auth.user_id || auth.user_id.startsWith("guest_")) {
    response.redirect("/login");
    return null;
  }
  // The User self-read policy lets the signed-in user read their own row.
  const me = use(serverData.get<{ email?: string }>("User", auth.user_id));
  return me?.email ?? "";
}
