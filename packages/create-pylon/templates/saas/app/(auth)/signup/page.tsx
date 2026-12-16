import { Link, type Metadata } from "@pylonsync/react";
import { AuthForm } from "@/components/auth/auth-form";
import { AuthHeading } from "@/components/auth/auth-heading";

export const metadata: Metadata = {
  title: "Create your account — Acme",
  robots: "noindex",
};

// `(auth)/signup/page.tsx` → `/signup`. The register mode of the same form;
// the `(auth)` layout supplies the frame and the signed-in redirect.
export default function SignupPage() {
  return (
    <>
      <AuthHeading title="Create an account">
        Have an account?{" "}
        <Link href="/login" className="font-medium text-foreground underline underline-offset-2">
          Sign in
        </Link>
      </AuthHeading>
      <AuthForm mode="signup" />
    </>
  );
}
