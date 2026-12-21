import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { siteConfig } from "@/lib/site.config";
import { WRAP } from "@/components/marketing";
import { LoginIsland } from "./login-island";

export const metadata: Metadata = {
  title: `Sign in, ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/login/page.tsx` → `/login`. The owner's sign-in. It sits outside the
// `(marketing)` route group, so it has no marketing nav or footer. A signed-in
// owner goes straight to the dashboard: `response.redirect` in the shell
// render is a real 307 before any HTML is sent.
export default function LoginPage({ auth, response }: PageProps) {
  // Signed in with a real account, not an anonymous guest? Skip the form.
  if (auth.user_id && !auth.user_id.startsWith("guest_")) response.redirect("/dashboard");
  const { brand } = siteConfig;
  return (
    <div className="flex min-h-screen flex-col bg-muted/40">
      <div className="border-b bg-background">
        <div className={`${WRAP} flex h-12 items-center`}>
          <Link href="/" className="text-[15px] font-semibold">
            {brand.name}
          </Link>
        </div>
      </div>
      <div className="flex flex-1 items-center justify-center px-5 py-16">
        <Card className="w-full max-w-sm">
          <CardHeader>
            <CardTitle className="text-xl">Curator sign in</CardTitle>
            <CardDescription>Review submissions and publish them to {brand.name}.</CardDescription>
          </CardHeader>
          <CardContent>
            <LoginIsland />
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
