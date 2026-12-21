"use client";

import { useId, useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader } from "@/components/ui/card";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputOTP, InputOTPGroup, InputOTPSlot } from "@/components/ui/input-otp";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import { useAuth } from "./MarketProvider";
import { AuthError, DEMO } from "./market";

type Mode = "login" | "register";

// The sign-in form shown wherever a write needs a real user (sell, make an
// offer, the dashboard). Email and password, prefilled with the seeded demo
// account. Sign-up is open, so no code is needed; if app.ts limits sign-up,
// the form asks for the code the server emails.
export function LoginCard({
  title = "Sign in to continue",
  blurb = "Use the demo account or create your own.",
  headingLevel = 2,
  onDone,
  className,
}: {
  title?: string;
  blurb?: string;
  headingLevel?: 1 | 2;
  /** Called after a successful sign-in or sign-up. */
  onDone?: () => void;
  className?: string;
}) {
  const { signIn, signUp } = useAuth();
  const [mode, setMode] = useState<Mode>("login");
  const [email, setEmail] = useState<string>(DEMO.email);
  const [password, setPassword] = useState<string>(DEMO.password);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  // Set once the server emailed a sign-up code; the form then asks for it.
  // This happens only when app.ts limits sign-up with `auth({ signup })`.
  const [codeSentTo, setCodeSentTo] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [codeLength, setCodeLength] = useState(6);
  const Heading = headingLevel === 1 ? "h1" : "h2";
  // One page can show two cards (the /me gate and the Sell sheet), so each
  // card's field ids are its own.
  const uid = useId();
  const fieldId = (field: string) => `${uid}-${field}`;

  function restartCodeStep() {
    setCodeSentTo(null);
    setCode("");
  }

  // `signupCode` is the emailed code, or undefined to ask for one.
  async function send(signupCode: string | undefined) {
    setBusy(true);
    setErr(null);
    try {
      if (mode === "login") {
        await signIn(email, password);
        onDone?.();
        return;
      }
      const result = await signUp(email, password, name, signupCode);
      if (result.done) {
        onDone?.();
        return;
      }
      setCodeSentTo(email.trim());
      setCodeLength(result.codeLength);
      // A dev server returns the code, so local sign-up needs no email.
      setCode(result.devCode ?? "");
    } catch (e) {
      setErr(messageFor(e));
    } finally {
      setBusy(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (mode === "register" && codeSentTo) {
      // A request with no code asks for a new one and replaces the old code,
      // so only "Send a new code" sends one.
      if (code.trim().length < codeLength) {
        setErr(`Enter the ${codeLength}-digit code from the email.`);
        return;
      }
      await send(code.trim());
      return;
    }
    await send(undefined);
  }

  function switchMode(next: Mode) {
    setMode(next);
    setErr(null);
    restartCodeStep();
    setEmail(next === "login" ? DEMO.email : "");
    setPassword(next === "login" ? DEMO.password : "");
  }

  return (
    <Card className={cn("market-rise mx-auto w-full max-w-sm", className)}>
      <CardHeader>
        <Heading className="font-display text-[28px] leading-tight">{title}</Heading>
        <CardDescription>{blurb}</CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        <Tabs value={mode} onValueChange={(next) => switchMode(next as Mode)}>
          <TabsList className="w-full" aria-label="Account">
            {/* A switch during a request would apply its answer to the other mode. */}
            <TabsTrigger value="login" disabled={busy}>
              Log in
            </TabsTrigger>
            <TabsTrigger value="register" disabled={busy}>
              Create account
            </TabsTrigger>
          </TabsList>
        </Tabs>
        <form onSubmit={submit} className="flex flex-col gap-5">
          <FieldGroup className="gap-4">
            {mode === "register" ? (
              <Field>
                <FieldLabel htmlFor={fieldId("name")}>Name</FieldLabel>
                <Input
                  id={fieldId("name")}
                  autoComplete="name"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="Pat Lee"
                  className="h-10"
                />
              </Field>
            ) : null}
            <Field>
              <FieldLabel htmlFor={fieldId("email")}>Email</FieldLabel>
              <Input
                id={fieldId("email")}
                type="email"
                required
                autoComplete="email"
                spellCheck={false}
                value={email}
                onChange={(e) => {
                  setEmail(e.target.value);
                  // A code belongs to the address it was sent to.
                  if (codeSentTo) restartCodeStep();
                }}
                disabled={busy}
                placeholder="you@example.com"
                className="h-10"
              />
            </Field>
            <Field>
              <FieldLabel htmlFor={fieldId("password")}>Password</FieldLabel>
              <Input
                id={fieldId("password")}
                type="password"
                required
                minLength={8}
                autoComplete={mode === "login" ? "current-password" : "new-password"}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder={mode === "register" ? "8 or more characters" : ""}
                className="h-10"
              />
            </Field>
            {mode === "register" && codeSentTo ? (
              <Field>
                <FieldLabel htmlFor={fieldId("code")}>Code</FieldLabel>
                <InputOTP
                  id={fieldId("code")}
                  maxLength={codeLength}
                  pattern="digits"
                  autoComplete="one-time-code"
                  value={code}
                  onValueChange={setCode}
                  // A new code replaces this field when it arrives.
                  disabled={busy}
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
                    disabled={busy}
                    // The code step stays until the server sends a new code, so a
                    // refused resend leaves the first code usable.
                    onClick={() => void send(undefined)}
                  >
                    Send a new code
                  </Button>
                </FieldDescription>
              </Field>
            ) : null}
          </FieldGroup>
          {err ? (
            <Alert variant="destructive">
              <AlertDescription>{err}</AlertDescription>
            </Alert>
          ) : null}
          <Button type="submit" size="lg" disabled={busy} className="h-11 rounded-full">
            {busy ? <Spinner /> : null}
            {mode === "login"
              ? busy
                ? "Logging in"
                : "Log in"
              : codeSentTo
                ? busy
                  ? "Creating account"
                  : "Create account"
                : busy
                  ? "Sending"
                  : "Create account"}
          </Button>
        </form>
      </CardContent>
    </Card>
  );
}

// The auth API errors carry a stable `code`. Branch on the code, not the message.
function messageFor(err: unknown): string {
  if (err instanceof AuthError) {
    switch (err.code) {
      case "INVALID_CREDENTIALS":
        return "The email or the password is wrong.";
      case "USER_EXISTS":
      case "EMAIL_TAKEN":
        return "An account with that email exists. Log in instead.";
      case "SIGNUP_RESTRICTED":
        return "This email cannot create an account here.";
      case "INVALID_CODE":
        return "That code is wrong or expired. Check the email, or send a new code.";
      case "WEAK_PASSWORD":
        return "Use a longer password.";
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
