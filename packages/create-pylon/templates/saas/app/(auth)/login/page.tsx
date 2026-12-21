import { Link, type Metadata } from "@pylonsync/react";
import { AuthForm } from "@/components/auth/auth-form";
import { AuthHeading } from "@/components/auth/auth-heading";

export const metadata: Metadata = {
  title: "Sign in — Acme",
  robots: "noindex",
};

// `(auth)/login/page.tsx` → `/login`. The `(auth)` layout owns the frame and
// the signed-in redirect; this page is the heading, the switch link, and the
// form.
export default function LoginPage() {
  return (
    <>
      <AuthHeading title="Sign in">
        No account?{" "}
        <Link href="/signup" className="font-medium text-foreground underline underline-offset-2">
          Create an account
        </Link>
      </AuthHeading>
      <AuthForm mode="login" />
    </>
  );
}
