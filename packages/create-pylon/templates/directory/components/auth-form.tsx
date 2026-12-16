"use client";

import { useState, type FormEvent } from "react";
import { ApiError, passwordLogin, passwordRegister, persistSession } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

export type AuthMode = "login" | "register";

/**
 * The owner's email and password form, in two modes. It calls the built-in
 * auth API (`/api/auth/password/*`), then `persistSession` stores the new
 * token so the sync engine and `callFn` act as the owner. That step matters
 * here: the public pages mint an anonymous guest session for the live votes,
 * and that guest token would otherwise replace the owner's, so the owner-only
 * `submissionsForOwner` call would run as a guest and fail. `onSignedIn` then
 * does a full navigation, so the server reads the session cookie.
 *
 * A directory has one curator: any account can sign in, but only the email in
 * PYLON_OWNER_EMAIL sees data (the submissionsForOwner function checks it).
 */
export function AuthForm({ onSignedIn }: { onSignedIn: () => void }) {
  const [mode, setMode] = useState<AuthMode>("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    setError(null);
    setPending(true);
    try {
      const session =
        mode === "login"
          ? await passwordLogin({ email, password })
          : await passwordRegister({ email, password });
      persistSession(session);
      onSignedIn();
    } catch (err) {
      setError(messageFor(err));
      setPending(false);
    }
  }

  return (
    <div className="flex flex-col gap-5">
      <form onSubmit={onSubmit}>
        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel htmlFor="email">Email</FieldLabel>
            <Input
              id="email"
              type="email"
              value={email}
              onChange={(event) => setEmail(event.target.value)}
              required
              autoComplete="email"
              placeholder="you@yourdirectory.com"
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="password">Password</FieldLabel>
            <Input
              id="password"
              type="password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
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
            {pending
              ? mode === "login"
                ? "Signing in…"
                : "Creating account…"
              : mode === "login"
                ? "Sign in"
                : "Create account"}
          </Button>
        </FieldGroup>
      </form>
      <p className="text-center text-sm text-muted-foreground">
        {mode === "login" ? "First time here?" : "Already have an account?"}{" "}
        <Button
          type="button"
          variant="link"
          className="h-auto p-0"
          // A switch during a request would apply its answer to the other mode.
          disabled={pending}
          onClick={() => {
            setMode(mode === "login" ? "register" : "login");
            setError(null);
          }}
        >
          {mode === "login" ? "Create the owner account" : "Sign in"}
        </Button>
      </p>
    </div>
  );
}

// `ApiError` carries a stable `.code`, so branch on the code, not the message.
function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "The email or the password is wrong.";
      case "USER_EXISTS":
      case "EMAIL_TAKEN":
        return "That email already has an account. Sign in.";
      case "WEAK_PASSWORD":
        return "Use a password of at least 10 characters.";
      case "PWNED_PASSWORD":
        return "That password is in a known data breach. Use a different password.";
      case "RATE_LIMITED":
        return "Too many attempts. Try again in one minute.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Something went wrong. Try again.";
}
