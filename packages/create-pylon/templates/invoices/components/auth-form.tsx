"use client";

import { useState, type FormEvent } from "react";
import {
  ApiError,
  isSignupCodeSent,
  passwordLogin,
  passwordRegister,
  persistSession,
} from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputOTP, InputOTPGroup, InputOTPSlot } from "@/components/ui/input-otp";

/**
 * One form, two modes. Calls the built-in auth API (`/api/auth/password/*`),
 * then `persistSession` writes the token so the sync engine and `callFn`
 * authenticate as this user on the next load.
 *
 * Sign-up is invite-only (app.ts), so creating an account takes two steps:
 * the first request checks the invite and emails a code, the second sends the
 * code and creates the account.
 *
 * No navigation afterwards: `persistSession` notifies the sync engine and the
 * client-side gate swaps the app in. Reloading would hand the decision to the
 * SSR cookie, which browsers withhold inside the builder's cross-site preview
 * iframe — that's the sign-in loop this avoids.
 */
export type AuthMode = "login" | "signup";

export function AuthForm({
  mode,
  onModeChange,
}: {
  mode: AuthMode;
  onModeChange: (mode: AuthMode) => void;
}) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  // Set once the server emailed a sign-up code; the form then asks for it.
  const [codeSentTo, setCodeSentTo] = useState<string | null>(null);
  const [code, setCode] = useState("");
  // Digits in the emailed code. The server sets it.
  const [codeLength, setCodeLength] = useState(6);

  function restartCodeStep() {
    setCodeSentTo(null);
    setCode("");
  }

  // `signupCode` is the emailed code, or undefined to ask for one.
  async function submit(signupCode: string | undefined) {
    setError(null);
    setPending(true);
    try {
      const session =
        mode === "login"
          ? await passwordLogin({ email, password })
          : await passwordRegister({
              email,
              password,
              ...(name.trim() ? { displayName: name.trim() } : {}),
              ...(signupCode ? { code: signupCode } : {}),
            });
      // No navigation: persistSession notifies the sync engine, RequireAuth
      // re-renders, and the app appears in place. A full page load here would
      // depend on the SSR session cookie, which a cross-site iframe withholds.
      persistSession(session);
    } catch (err) {
      if (isSignupCodeSent(err)) {
        setCodeSentTo(email.trim());
        setCodeLength(err.codeLength);
        // A dev server returns the code, so local sign-up needs no email.
        setCode(err.devCode ?? "");
      } else {
        // The server replaces the code before it sends the email, so after a
        // failed send the code on screen no longer works.
        if (codeSentTo && err instanceof ApiError && err.code === "EMAIL_SEND_FAILED") restartCodeStep();
        setError(messageFor(err));
      }
      setPending(false);
    }
  }

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    if (mode === "signup" && codeSentTo) {
      // A request with no code asks for a new one and replaces the old code,
      // so only "Send a new code" sends one.
      if (code.trim().length < codeLength) {
        setError(`Enter the ${codeLength}-digit code from the email.`);
        return;
      }
      await submit(code.trim());
      return;
    }
    await submit(undefined);
  }

  return (
    <div className="flex flex-col gap-5">
      <form onSubmit={onSubmit}>
        <FieldGroup className="gap-4">
          {mode === "signup" ? (
            <Field>
              <FieldLabel htmlFor="name">Name</FieldLabel>
              <Input
                id="name"
                value={name}
                onChange={(event) => setName(event.target.value)}
                autoComplete="name"
                placeholder="Jordan Lee"
              />
            </Field>
          ) : null}
          <Field>
            <FieldLabel htmlFor="email">Email</FieldLabel>
            <Input
              id="email"
              type="email"
              value={email}
              onChange={(event) => {
                setEmail(event.target.value);
                if (codeSentTo) restartCodeStep();
              }}
              // A code that arrives after an edit would belong to the old address.
              disabled={pending}
              required
              autoComplete="email"
              placeholder="you@company.com"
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
          {codeSentTo ? (
            <Field>
              <FieldLabel htmlFor="code">Code</FieldLabel>
              <InputOTP
                id="code"
                maxLength={codeLength}
                pattern="digits"
                autoComplete="one-time-code"
                value={code}
                onValueChange={setCode}
                // A new code replaces this field when it arrives.
                disabled={pending}
              >
                <InputOTPGroup>
                  {Array.from({ length: codeLength }, (_, index) => (
                    <InputOTPSlot key={index} index={index} />
                  ))}
                </InputOTPGroup>
              </InputOTP>
              <FieldDescription>
                We sent a code to {codeSentTo}.{" "}
                <Button
                  type="button"
                  variant="link"
                  className="h-auto p-0 align-baseline"
                  disabled={pending}
                  // The code step stays until the server sends a new code: a
                  // refused resend leaves the first code usable.
                  onClick={() => void submit(undefined)}
                >
                  Send a new code
                </Button>
              </FieldDescription>
            </Field>
          ) : null}
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <Button type="submit" disabled={pending} className="w-full">
            {pending
              ? mode === "login"
                ? "Signing in…"
                : codeSentTo
                  ? "Creating account…"
                  : "Sending code…"
              : mode === "login"
                ? "Sign in"
                : codeSentTo
                  ? "Create account"
                  : "Continue"}
          </Button>
        </FieldGroup>
      </form>

      <p className="text-center text-xs text-muted-foreground">
        {mode === "login" ? "Invited to the team?" : "Already have an account?"}{" "}
        <Button
          type="button"
          variant="link"
          className="h-auto p-0 text-xs"
          // A switch during a request would apply its answer to the other mode.
          disabled={pending}
          onClick={() => {
            onModeChange(mode === "login" ? "signup" : "login");
            setError(null);
            restartCodeStep();
          }}
        >
          {mode === "login" ? "Create your account" : "Sign in"}
        </Button>
      </p>
    </div>
  );
}

// `ApiError` carries a stable `.code`, so branch on the code rather than the
// message — the copy here is ours, the message is the framework's.
function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "Wrong email or password.";
      case "USER_EXISTS":
      case "EMAIL_TAKEN":
        return "That email already has an account. Sign in instead.";
      case "SIGNUP_RESTRICTED":
        return "This email is not invited. Ask a teammate to invite you from the Team page.";
      case "INVALID_CODE":
        return "That code is wrong or expired. Check the email, or send a new code.";
      case "WEAK_PASSWORD":
        return "Pick a longer password — at least 10 characters.";
      case "PWNED_PASSWORD":
        return "That password has appeared in a known breach. Choose another.";
      case "RATE_LIMITED":
        return "Too many attempts — try again in a minute.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Something went wrong. Try again.";
}
