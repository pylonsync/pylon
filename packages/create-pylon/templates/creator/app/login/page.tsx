import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { Card, CardContent } from "@/components/ui/card";
import { siteConfig } from "@/lib/site.config";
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
  const { brand, newsletter } = siteConfig;
  return (
    <div className="font-display flex min-h-screen flex-col bg-paper px-6 text-ink">
      <div className="mx-auto flex h-16 w-full max-w-[40rem] items-center">
        <Link href="/" className="text-[17px] font-medium text-ink">
          {brand.name}
        </Link>
      </div>
      <div className="flex flex-1 items-center justify-center pb-24">
        <div className="w-full max-w-[380px]">
          <h1 className="text-[2rem] leading-tight font-medium">Sign in</h1>
          <p className="mt-2 text-[17px] text-ink-2 italic">
            Owner access to {newsletter.name} subscribers.
          </p>
          <Card className="mt-8 font-sans">
            <CardContent>
              <LoginIsland />
            </CardContent>
          </Card>
        </div>
      </div>
    </div>
  );
}
