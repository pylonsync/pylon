import type { Metadata, PageProps } from "@pylonsync/react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { AppMark } from "@/components/app-mark";
import { LoginForm } from "./login-form";

export const metadata: Metadata = { title: "Sign in", robots: "noindex" };

// `/login` — the owner signs in with a one-time code sent to their email.
export default function LoginPage({ auth, response }: PageProps) {
  if (auth.user_id && !auth.user_id.startsWith("guest_") && auth.is_admin) response.redirect("/");
  return (
    <main className="flex min-h-dvh items-center justify-center bg-canvas px-4 py-10">
      <Card className="w-full max-w-[380px] gap-6 rounded-[1.4rem] px-2 py-7 shadow-[0_1px_2px_rgb(0_0_0/0.04),0_24px_48px_-24px_rgb(0_0_0/0.12)]">
        <CardHeader>
          <AppMark className="mb-4 size-11 rounded-[0.9rem]" />
          <CardTitle className="text-[22px] font-semibold tracking-[-0.02em]">Sign in to your assistant</CardTitle>
          <CardDescription className="text-[13px] leading-relaxed">
            Use the owner email in PYLON_ADMIN_EMAILS. We send a code to the email to prove that it is yours.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <LoginForm />
        </CardContent>
      </Card>
    </main>
  );
}
