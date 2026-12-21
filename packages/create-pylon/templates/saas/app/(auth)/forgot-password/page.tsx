import { type Metadata } from "@pylonsync/react";
import { ForgotPasswordForm } from "@/components/auth/recovery-forms";
import { AuthHeading } from "@/components/auth/auth-heading";

export const metadata: Metadata = {
  title: "Reset your password — Acme",
  robots: "noindex",
};

export default function ForgotPasswordPage() {
  return (
    <>
      <AuthHeading title="Reset your password">Enter your email. We send you a link to set a new password.</AuthHeading>
      <ForgotPasswordForm />
    </>
  );
}
