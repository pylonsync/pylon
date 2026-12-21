"use client";

import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { FieldSeparator } from "@/components/ui/field";
import { GitHubIcon, GoogleIcon } from "./oauth-icons";

/**
 * Social sign-in buttons, only for providers the server reports
 * (GET /api/auth/providers). Set PYLON_OAUTH_GOOGLE_CLIENT_ID,
 * _CLIENT_SECRET, and _REDIRECT (GitHub: PYLON_OAUTH_GITHUB_*) and the button
 * shows with no code change. Nothing renders while the list loads.
 */
export function OAuthButtons({ destination }: { destination: string }) {
  const [providers, setProviders] = useState<string[] | null>(null);

  useEffect(() => {
    let alive = true;
    fetch("/api/auth/providers")
      .then((r) => (r.ok ? r.json() : []))
      .then((list: Array<{ provider: string }>) => {
        if (alive) setProviders(list.map((p) => p.provider));
      })
      .catch(() => {
        if (alive) setProviders([]);
      });
    return () => {
      alive = false;
    };
  }, []);

  if (!providers || providers.length === 0) return null;
  return (
    <>
      <FieldSeparator>Or continue with</FieldSeparator>
      <div className="grid gap-2">
        {providers.includes("google") ? (
          <Button
            variant="outline"
            size="lg"
            render={<a href={`/api/auth/login/google?callback=${destination}&redirect=1`} />}
          >
            <GoogleIcon />
            Google
          </Button>
        ) : null}
        {providers.includes("github") ? (
          <Button
            variant="outline"
            size="lg"
            render={<a href={`/api/auth/login/github?callback=${destination}&redirect=1`} />}
          >
            <GitHubIcon />
            GitHub
          </Button>
        ) : null}
      </div>
    </>
  );
}
