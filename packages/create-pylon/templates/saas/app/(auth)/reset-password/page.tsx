import { type Metadata, type PageProps } from "@pylonsync/react";
import { ResetPasswordForm } from "@/components/auth/recovery-forms";
import { AuthHeading } from "@/components/auth/auth-heading";

export const metadata: Metadata = {
  title: "Choose a new password — Acme",
  robots: "noindex",
};

// The reset email links here with `?token=…` (the server builds
// `<PYLON_PUBLIC_URL>/reset-password?token=…`).
export default function ResetPasswordPage({ searchParams }: PageProps) {
  const raw = (searchParams as Record<string, string | string[] | undefined> | undefined)?.token;
  const token = Array.isArray(raw) ? (raw[0] ?? "") : (raw ?? "");
  return (
    <>
      <AuthHeading title="Choose a new password">Enter a new password for your account.</AuthHeading>
      <ResetPasswordForm token={token} />
    </>
  );
}
