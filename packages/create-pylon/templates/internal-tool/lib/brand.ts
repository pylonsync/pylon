// The product name, in one place. The sidebar, the sign-in screen, the page
// titles, and the drawer on phones all read it. Rename the product here; the
// mark is in components/brand-mark.tsx and the favicon is app/icon.svg. The
// workspace name on the Settings page is separate, and admins change it there.

export const BRAND = {
  name: "__APP_NAME__",
  /** One line on the sign-in screen: what the app holds and who sees it. */
  description: "Your team's requests and approvals. Only people on the team can sign in.",
} as const;
