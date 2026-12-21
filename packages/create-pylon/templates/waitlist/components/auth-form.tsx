"use client";

import { useState, type FormEvent } from "react";
import {
  passwordLogin,
  passwordRegister,
  persistSession,
  ApiError,
} from "@pylonsync/client";
import { Button } from "@/components/ui/button";
import { Field, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

// The owner's email and password form, with two modes. It calls the built-in
// auth API (`passwordLogin` and `passwordRegister` POST to
// `/api/auth/password/*`). Then `persistSession` writes the new token to local
// storage, so the sync engine and `callFn` act as the owner on the next load.
// This matters here: the landing page mints a guest session for the live
// count, and that guest token would otherwise stay in use, so the owner-only
// `waitlistStats` call would run as a guest and fail. The full navigation to
// /dashboard makes the server read the new session cookie.
//
// A waitlist has one owner. Anyone can make an account, but only the email in
// PYLON_OWNER_EMAIL sees data. The waitlistStats function enforces it.
export function AuthForm() {
  const [mode, setMode] = useState<"login" | "signup">("login");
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
      // Use this session from now on, in place of a guest token.
      persistSession(session);
      window.location.assign("/dashboard");
    } catch (err) {
      setError(messageFor(err));
      setPending(false);
    }
  }

  return (
    <div className="flex flex-col gap-5">
      <form onSubmit={onSubmit} className="flex flex-col gap-5">
        <FieldGroup className="gap-4">
          <Field>
            <FieldLabel htmlFor="auth-email">Email</FieldLabel>
            <Input
              id="auth-email"
              type="email"
              value={email}
              onChange={(event) => setEmail(event.target.value)}
              required
              autoComplete="email"
              placeholder="you@yourbusiness.com"
              className="h-10"
            />
          </Field>
          <Field data-invalid={error ? true : undefined}>
            <FieldLabel htmlFor="auth-password">Password</FieldLabel>
            <Input
              id="auth-password"
              type="password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              required
              autoComplete={mode === "login" ? "current-password" : "new-password"}
              placeholder={mode === "login" ? "Your password" : "10 characters or more"}
              aria-invalid={error ? true : undefined}
              className="h-10"
            />
            {error ? <FieldError>{error}</FieldError> : null}
          </Field>
        </FieldGroup>
        <Button type="submit" size="lg" disabled={pending} className="h-10 w-full">
          {pending
            ? mode === "login"
              ? "Signing in…"
              : "Creating the account…"
            : mode === "login"
              ? "Sign in"
              : "Create account"}
        </Button>
      </form>

      <p className="text-center text-sm text-muted-foreground">
        {mode === "login" ? "First time here?" : "Have an account?"}{" "}
        <Button
          type="button"
          variant="link"
          className="h-auto p-0 text-foreground"
          // A switch during a request would apply its answer to the other mode.
          disabled={pending}
          onClick={() => {
            setMode(mode === "login" ? "signup" : "login");
            setError(null);
          }}
        >
          {mode === "login" ? "Create the owner account" : "Sign in"}
        </Button>
      </p>
    </div>
  );
}

// Map the auth error codes to copy. `ApiError` has a stable `.code`, so the
// branch reads the code, not the message.
function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "The email or the password is wrong.";
      case "USER_EXISTS":
        return "An account with this email exists. Sign in.";
      case "WEAK_PASSWORD":
        return "Use a password with 10 characters or more.";
      case "PWNED_PASSWORD":
        return "This password is in a known data breach. Use a different password.";
      case "RATE_LIMITED":
        return "Too many attempts. Try again in one minute.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "The request failed. Try again.";
}
