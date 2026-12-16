import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { Card, CardContent } from "@/components/ui/card";
import { AuthForm } from "@/components/auth-form";
import { siteConfig } from "@/lib/site.config";

export const metadata: Metadata = {
  title: `Sign in · ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/login/page.tsx` is `/login`, the owner's sign-in. It is outside the
// `(marketing)` route group, so it has no marketing nav or footer. A signed-in
// owner goes straight to the dashboard: `response.redirect` during the shell
// render is a real 307 before any HTML is sent.
export default function LoginPage({ auth, response }: PageProps) {
  // A real account, not an anonymous guest, skips the form.
  if (auth.user_id && !auth.user_id.startsWith("guest_")) response.redirect("/dashboard");
  const { brand } = siteConfig;
  return (
    <div className="flex min-h-dvh flex-col px-6">
      <div className="mx-auto flex h-16 w-full max-w-5xl items-center">
        <Link href="/" className="font-display text-[17px] font-bold tracking-tight">
          {brand.name}
        </Link>
      </div>
      <div className="flex flex-1 items-center justify-center pb-24">
        <div className="w-full max-w-[380px]">
          <h1 className="font-display text-[1.75rem] font-bold leading-tight tracking-[-0.02em]">
            Sign in to the waitlist
          </h1>
          <p className="mt-2 text-sm text-muted-foreground">
            The owner sees the signups and exports them.
          </p>
          <Card className="mt-8">
            <CardContent className="py-2">
              <AuthForm />
            </CardContent>
          </Card>
        </div>
      </div>
    </div>
  );
}
