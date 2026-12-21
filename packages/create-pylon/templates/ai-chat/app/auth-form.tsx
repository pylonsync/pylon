"use client";

import { useState, type FormEvent } from "react";
import { callFn } from "@pylonsync/react";
import { ApiError, passwordLogin, passwordRegister, persistSession } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";

// Email and password sign-in, in two modes. Before signing in, a guest asks
// the server for a one-time claim code (`prepareGuestClaim`). After the new
// session is stored, `claimGuestHistory` uses the code to move the guest's
// conversations to the account. Then a full page load lets the server render
// with the new session cookie.
export function AuthForm({ next }: { next: string }) {
  const [mode, setMode] = useState<"login" | "register">("login");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setPending(true);

    let claimCode: string | null = null;
    try {
      const r = await callFn<{ code: string | null }>("prepareGuestClaim");
      claimCode = r.code;
    } catch {
      /* no guest session: nothing to move */
    }

    try {
      const session =
        mode === "login" ? await passwordLogin({ email, password }) : await passwordRegister({ email, password });
      persistSession(session);
      if (claimCode) {
        try {
          await callFn("claimGuestHistory", { code: claimCode }, { token: session.token });
        } catch {
          /* sign-in succeeded; the guest chats stay with the guest session */
        }
      }
      window.location.assign(next);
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
              className="h-11 text-[15px]"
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
              className="h-11 text-[15px]"
            />
          </Field>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <Button type="submit" size="lg" disabled={pending} className="h-11 w-full rounded-full text-[14.5px]">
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

// Maps the framework's auth error codes to messages.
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
        return "That password appears in a known data breach. Choose a different one.";
      case "RATE_LIMITED":
        return "Too many attempts. Try again in a minute.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Something went wrong. Try again.";
}
