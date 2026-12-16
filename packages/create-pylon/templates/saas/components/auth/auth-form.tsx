"use client";

import { useState, type FormEvent } from "react";
import { Link } from "@pylonsync/react";
import { AlertCircle, Lock, Mail, UserRound } from "lucide-react";
import { passwordLogin, passwordRegister, persistSession } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { InputGroupInput } from "@/components/ui/input-group";
import { InputOTP, InputOTPGroup, InputOTPSlot } from "@/components/ui/input-otp";
import { messageFor } from "./auth-messages";
import { IconField } from "./icon-field";
import { OAuthButtons } from "./oauth-buttons";
import { postJson } from "./post-json";

const CODE_LENGTH = 6;

// The email/password form shared by /login and /signup, plus an email-code
// path ("Email me a code") for people who never set a password. Every path
// calls the built-in auth API (`/api/auth/password/*`, `/api/auth/magic/*`).
//
// On success the server sets the session cookie and returns the token;
// `persistSession` makes the sync engine use the new identity at once (a
// stale guest token in localStorage would otherwise shadow the cookie on the
// engine's calls). Sign-up then goes to /onboarding, which creates the
// workspace; sign-in goes to /dashboard.
export function AuthForm({ mode }: { mode: "login" | "signup" }) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [codeSent, setCodeSent] = useState(false);
  const [method, setMethod] = useState<"password" | "code">("password");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const destination = mode === "login" ? "/dashboard" : "/onboarding";
  const signupFields = mode === "signup" && method === "password";

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    setError(null);
    // A request with no code would send a new code and replace the old one,
    // so the form refuses to continue until the full code is in.
    if (method === "code" && codeSent && code.trim().length < CODE_LENGTH) {
      setError(`Enter the ${CODE_LENGTH}-digit code from the email.`);
      return;
    }
    setPending(true);
    try {
      if (method === "code") {
        if (!codeSent) {
          const sent = await postJson<{ dev_code?: string }>("/api/auth/magic/send", { email });
          setCodeSent(true);
          // A dev server returns the code, so local sign-in needs no email.
          if (sent.dev_code) setCode(sent.dev_code);
          setPending(false);
          return;
        }
        const session = await postJson<{ token: string; user_id?: string | null }>("/api/auth/magic/verify", {
          email,
          code,
        });
        persistSession({ token: session.token, user_id: session.user_id ?? "" });
        // A code sign-in can create the account; the wizard sends a person
        // whose workspace is set up on to the dashboard.
        window.location.assign("/onboarding");
        return;
      }
      const session =
        mode === "login"
          ? await passwordLogin({ email, password })
          : await passwordRegister({ email, password, ...(name.trim() ? { displayName: name.trim() } : {}) });
      persistSession(session);
      window.location.assign(destination);
    } catch (err) {
      setError(messageFor(err));
      setPending(false);
    }
  }

  function switchMethod() {
    setMethod(method === "password" ? "code" : "password");
    setCodeSent(false);
    setCode("");
    setError(null);
  }

  const submitLabel = pending
    ? method === "code" && !codeSent
      ? "Sending…"
      : mode === "signup" && method === "password"
        ? "Creating account…"
        : "Signing in…"
    : method === "code"
      ? codeSent
        ? "Continue"
        : "Email me a code"
      : mode === "login"
        ? "Sign in"
        : "Create account";

  return (
    <div className="grid gap-5">
      <form onSubmit={onSubmit} className="grid gap-4">
        <FieldGroup className="gap-4">
          {signupFields ? (
            <IconField id="name" label="Full name" icon={<UserRound />}>
              <InputGroupInput
                id="name"
                required
                autoComplete="name"
                maxLength={60}
                placeholder="Dana Reyes"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
            </IconField>
          ) : null}
          <IconField id="email" label="Email" icon={<Mail />}>
            <InputGroupInput
              id="email"
              type="email"
              required
              autoComplete="email"
              placeholder="you@company.com"
              // readOnly, not disabled: a disabled control dims the whole
              // InputGroup. The address cannot change after the code is sent.
              readOnly={codeSent}
              aria-readonly={codeSent || undefined}
              value={email}
              onChange={(e) => setEmail(e.target.value)}
            />
          </IconField>
          {method === "password" ? (
            <IconField
              id="password"
              label="Password"
              icon={<Lock />}
              trailing={
                mode === "login" ? (
                  <Link
                    href="/forgot-password"
                    className="text-xs font-normal text-muted-foreground underline underline-offset-2 hover:text-foreground"
                  >
                    Forgot your password?
                  </Link>
                ) : null
              }
              description={mode === "signup" ? "At least 10 characters." : undefined}
            >
              <InputGroupInput
                id="password"
                type="password"
                required
                autoComplete={mode === "login" ? "current-password" : "new-password"}
                placeholder={mode === "login" ? "Your password" : "Choose a password"}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </IconField>
          ) : codeSent ? (
            <Field>
              <FieldLabel htmlFor="code">Code</FieldLabel>
              <InputOTP
                id="code"
                maxLength={CODE_LENGTH}
                pattern="digits"
                autoComplete="one-time-code"
                value={code}
                onValueChange={setCode}
                disabled={pending}
              >
                <InputOTPGroup>
                  {Array.from({ length: CODE_LENGTH }, (_, index) => (
                    <InputOTPSlot key={index} index={index} />
                  ))}
                </InputOTPGroup>
              </InputOTP>
              <FieldDescription>We sent a code to {email}.</FieldDescription>
            </Field>
          ) : null}
        </FieldGroup>
        {signupFields ? (
          <p className="text-xs text-muted-foreground">
            When you create an account, you agree to the{" "}
            <Link href="/company/terms" className="underline underline-offset-2 hover:text-foreground">
              terms
            </Link>{" "}
            and the{" "}
            <Link href="/company/privacy" className="underline underline-offset-2 hover:text-foreground">
              privacy policy
            </Link>
            .
          </p>
        ) : null}
        <Button
          type="submit"
          size="lg"
          className="w-full"
          disabled={pending || (method === "code" && codeSent && code.length !== CODE_LENGTH)}
        >
          {submitLabel}
        </Button>
        {/* Below the button, so an error does not move the button the
            person just pressed. */}
        {error ? (
          <Alert variant="destructive" role="alert">
            <AlertCircle />
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
      </form>

      <Button
        type="button"
        variant="link"
        className="h-auto text-muted-foreground"
        // A switch during a request would apply its answer to the other method.
        disabled={pending}
        onClick={switchMethod}
      >
        {method === "password" ? "Email me a sign-in code" : "Use a password"}
      </Button>

      <OAuthButtons destination={destination} />
    </div>
  );
}
