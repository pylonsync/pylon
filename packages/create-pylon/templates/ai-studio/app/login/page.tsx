import { Link, type Metadata, type PageProps } from "@pylonsync/react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { BrandMark } from "@/components/studio/brand-mark";
import { AuthForm } from "../auth-form";
import { siteConfig } from "@/lib/site.config";

export const metadata: Metadata = {
  title: `Sign in to ${siteConfig.brand.name}`,
  robots: "noindex",
};

// `app/login/page.tsx` → `/login`. Sign-in is required to use the studio
// (generations are tied to your account). It sits outside the `(studio)` route
// group, so it renders bare — no app top bar. Already signed in? Skip
// back to the studio — `response.redirect` in the synchronous shell render is a
// real 307 before any HTML is sent.
export default function LoginPage({ auth, response }: PageProps) {
  // Already signed in (a real account, not an anonymous guest)? Skip the form.
  if (auth.user_id && !auth.user_id.startsWith("guest_")) response.redirect("/");
  const { brand } = siteConfig;
  return (
    <main className="flex min-h-dvh items-center justify-center bg-paper px-4 py-12">
      <Card className="w-full max-w-[400px] gap-6 rounded-2xl py-7 shadow-sm">
        <CardHeader className="px-7">
          <Link href="/" className="inline-flex w-max" aria-label={`${brand.name} home`}>
            <BrandMark className="size-9 rounded-xl text-base" />
          </Link>
          <CardTitle className="mt-4 text-[22px] font-semibold tracking-tight">Sign in to {brand.name}</CardTitle>
          <CardDescription className="text-[13px]">Create an account or sign in to start generating.</CardDescription>
        </CardHeader>
        <CardContent className="px-7">
          <AuthForm />
        </CardContent>
      </Card>
    </main>
  );
}
