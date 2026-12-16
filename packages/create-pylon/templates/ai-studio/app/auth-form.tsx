"use client";

import { useState, type FormEvent } from "react";
import {
  passwordLogin,
  passwordRegister,
  persistSession,
  ApiError,
} from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

// The email/password form — one form, two modes. It calls the built-in auth API
// directly (`passwordLogin` / `passwordRegister` POST to `/api/auth/password/*`),
// then `persistSession` writes the freshly-minted token to local storage so the
// sync engine authenticates as the real account on the next load. We then do a
// full navigation to "/" so the SSR runtime re-resolves auth from the HttpOnly
// cookie and renders the studio.
//
// Sign-in is REQUIRED to use the studio: generations are owner-scoped to your
// account, so the home page redirects unauthenticated visitors here.
export function AuthForm() {
  const [mode, setMode] = useState<"login" | "register">("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setPending(true);
    try {
      const session =
        mode === "login"
          ? await passwordLogin({ email, password })
          : await passwordRegister({ email, password });
      // Make this session authoritative, replacing any anonymous guest token.
      persistSession(session);
      window.location.assign("/");
    } catch (err) {
      setError(messageFor(err));
      setPending(false);
    }
  }

  return (
    <div className="space-y-5">
      <form onSubmit={onSubmit}>
        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel htmlFor="email">Email</FieldLabel>
            <Input
              id="email"
              type="email"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              required
              autoComplete="email"
              placeholder="you@example.com"
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="password">Password</FieldLabel>
            <Input
              id="password"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              required
              autoComplete={mode === "login" ? "current-password" : "new-password"}
              placeholder={mode === "login" ? "Your password" : "At least 10 characters"}
            />
          </Field>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <Button type="submit" size="lg" disabled={pending} className="w-full">
            {pending ? "Signing in…" : mode === "login" ? "Sign in" : "Create account"}
          </Button>
        </FieldGroup>
      </form>

      <p className="text-center text-[13.5px] text-muted-foreground">
        {mode === "login" ? "New here?" : "Already have an account?"}{" "}
        <Button
          variant="link"
          className="h-auto p-0 text-[13.5px]"
          // A switch during a request would apply its answer to the other mode.
          disabled={pending}
          onClick={() => {
            setMode(mode === "login" ? "register" : "login");
            setError(null);
          }}
        >
          {mode === "login" ? "Create an account" : "Sign in"}
        </Button>
      </p>
    </div>
  );
}

// Map the framework's auth error codes to friendly copy. `ApiError` carries a
// stable `.code` so you branch on the code, not the message.
function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "Wrong email or password.";
      case "USER_EXISTS":
        return "That email is already registered. Sign in instead.";
      case "WEAK_PASSWORD":
        return "Use at least 10 characters.";
      case "PWNED_PASSWORD":
        return "That password has appeared in a known data breach. Choose a different one.";
      case "RATE_LIMITED":
        return "Too many attempts. Try again in a minute.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Something went wrong. Try again.";
}
