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
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";

export type AuthMode = "login" | "signup";

/**
 * The owner's email and password form, with a tab for each mode. It calls
 * the built-in auth API (`passwordLogin` / `passwordRegister` POST to
 * `/api/auth/password/*`), then `persistSession` stores the new token so the
 * sync engine and `callFn` act as the owner.
 *
 * Storing the token matters here: the landing page opens an anonymous guest
 * session for the live booking picker, and that guest token would otherwise stay in
 * use, so the owner-only `bookingsForOwner` call would run as a guest and fail. A full
 * navigation to /dashboard then lets the server read the session cookie and
 * render the dashboard.
 *
 * Only the account whose email matches PYLON_OWNER_EMAIL sees bookings
 * (functions/bookingsForOwner.ts). If app.ts limits sign-up with `auth({ signup })`,
 * creating an account takes two requests: the first emails a code, the
 * second sends the code and creates the account.
 */
export function AuthForm({ defaultMode = "login" }: { defaultMode?: AuthMode }) {
  const [mode, setMode] = useState<AuthMode>(defaultMode);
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
          : await passwordRegister({ email, password, ...(signupCode ? { code: signupCode } : {}) });
      persistSession(session);
      window.location.assign("/dashboard");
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
    <div className="flex flex-col gap-6">
      <Tabs
        value={mode}
        onValueChange={(next) => {
          if (next === "login" || next === "signup") {
            setMode(next);
            setError(null);
            restartCodeStep();
          }
        }}
      >
        <TabsList className="w-full" aria-label="Account">
          {/* A switch during a request would apply its answer to the other mode. */}
          <TabsTrigger value="login" disabled={pending}>
            Sign in
          </TabsTrigger>
          <TabsTrigger value="signup" disabled={pending}>
            Create account
          </TabsTrigger>
        </TabsList>
      </Tabs>
      <form onSubmit={onSubmit} className="flex flex-col gap-6">
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="auth-email">Email</FieldLabel>
            <Input
              id="auth-email"
              type="email"
              required
              autoComplete="email"
              placeholder="you@yourbusiness.com"
              value={email}
              onChange={(event) => {
                setEmail(event.target.value);
                // A code belongs to the address it was sent to.
                if (codeSentTo) restartCodeStep();
              }}
              disabled={pending}
              className="h-10"
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="auth-password">Password</FieldLabel>
            <Input
              id="auth-password"
              type="password"
              required
              autoComplete={mode === "login" ? "current-password" : "new-password"}
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              className="h-10"
            />
            {mode === "signup" ? <FieldDescription>Use 10 characters or more.</FieldDescription> : null}
          </Field>
          {mode === "signup" && codeSentTo ? (
            <Field>
              <FieldLabel htmlFor="auth-code">Code</FieldLabel>
              <InputOTP
                id="auth-code"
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
                  // The code step stays until the server sends a new code, so a
                  // refused resend leaves the first code usable.
                  onClick={() => void submit(undefined)}
                >
                  Send a new code
                </Button>
              </FieldDescription>
            </Field>
          ) : null}
        </FieldGroup>
        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <Button type="submit" size="lg" disabled={pending} className="h-11 font-display text-[20px] tracking-[0.04em]">
          {pending ? "Wait…" : mode === "login" ? "Sign in" : "Create the owner account"}
        </Button>
      </form>
    </div>
  );
}

// The auth API errors carry a stable `.code`. Branch on the code, not the message.
function messageFor(err: unknown): string {
  if (err instanceof ApiError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "The email or the password is wrong.";
      case "USER_EXISTS":
      case "EMAIL_TAKEN":
        return "An account with that email exists. Sign in instead.";
      case "SIGNUP_RESTRICTED":
        return "This email cannot create an account here.";
      case "INVALID_CODE":
        return "That code is wrong or expired. Check the email, or send a new code.";
      case "WEAK_PASSWORD":
        return "Use a longer password: 10 characters or more.";
      case "PWNED_PASSWORD":
        return "That password is in a known data breach. Use a different password.";
      case "RATE_LIMITED":
        return "Too many attempts. Wait a minute and try again.";
      default:
        return err.message;
    }
  }
  if (err instanceof Error) return err.message;
  return "Sign-in failed. Try again.";
}
