"use client";

import { useState, type FormEvent } from "react";
import { ApiError, persistSession } from "@pylonsync/client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputOTP, InputOTPGroup, InputOTPSlot } from "@/components/ui/input-otp";

async function post<T>(path: string, body: unknown): Promise<T> {
  const res = await fetch(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    credentials: "include",
    body: JSON.stringify(body),
  });
  const json = (await res.json().catch(() => ({}))) as T & { error?: { code?: string; message?: string } };
  if (!res.ok || json.error) {
    throw new ApiError(json.error?.code ?? `HTTP_${res.status}`, json.error?.message ?? "Request failed", res.status);
  }
  return json;
}

function messageFor(err: unknown): string {
  if (err instanceof ApiError && err.code === "INVALID_CODE") return "That code is wrong or expired. Send a new code.";
  if (err instanceof ApiError && err.code === "RATE_LIMITED") return "Too many attempts. Try again in a minute.";
  return err instanceof Error ? err.message : "Sign-in failed.";
}

// Email code sign-in (POST /api/auth/magic/send, then /verify). The verified
// code is what lets Pylon promote the owner email to admin.
export function LoginForm() {
  const [email, setEmail] = useState("");
  const [code, setCode] = useState("");
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [codeLength, setCodeLength] = useState(6);
  const [devCode, setDevCode] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function sendCode() {
    const res = await post<{ dev_code?: string; codeLength?: number }>("/api/auth/magic/send", { email });
    setCodeLength(res.codeLength ?? 6);
    // `pylon dev` returns the code in the response instead of emailing it.
    setDevCode(res.dev_code ?? null);
    setCode(res.dev_code ?? "");
    setSentTo(email.trim());
  }

  async function onSubmit(e: FormEvent) {
    e.preventDefault();
    setError(null);
    setPending(true);
    try {
      if (!sentTo) {
        await sendCode();
        setPending(false);
        return;
      }
      const session = await post<{ token: string; user_id?: string | null }>("/api/auth/magic/verify", {
        email,
        code: code.trim(),
      });
      persistSession({ token: session.token, user_id: session.user_id ?? "" });
      // An identity change: load a fresh document so the server renders as the owner.
      window.location.assign("/");
    } catch (err) {
      setError(messageFor(err));
      setPending(false);
    }
  }

  function changeEmail() {
    setSentTo(null);
    setCode("");
    setDevCode(null);
    setError(null);
  }

  return (
    <form onSubmit={onSubmit}>
      <FieldGroup className="gap-4">
        <Field>
          <FieldLabel htmlFor="email">Email</FieldLabel>
          <Input
            id="email"
            type="email"
            required
            autoComplete="email"
            value={email}
            disabled={sentTo !== null || pending}
            onChange={(e) => setEmail(e.target.value)}
            placeholder="you@example.com"
          />
        </Field>
        {sentTo ? (
          <Field>
            <FieldLabel htmlFor="code">Code</FieldLabel>
            <InputOTP
              id="code"
              maxLength={codeLength}
              pattern="digits"
              autoComplete="one-time-code"
              autoFocus
              value={code}
              onValueChange={setCode}
              disabled={pending}
            >
              <InputOTPGroup>
                {Array.from({ length: codeLength }, (_, index) => (
                  <InputOTPSlot key={index} index={index} />
                ))}
              </InputOTPGroup>
            </InputOTP>
            <FieldDescription>
              {devCode
                ? "Development server: the code is filled in for you."
                : `We sent a code to ${sentTo}. It expires in 10 minutes.`}
            </FieldDescription>
          </Field>
        ) : null}
        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <Button type="submit" size="lg" disabled={pending || (sentTo !== null && code.length < codeLength)} className="w-full rounded-full bg-bubble-out text-bubble-out-text hover:bg-bubble-out/90">
          {pending ? (sentTo ? "Signing in…" : "Sending code…") : sentTo ? "Sign in" : "Send code"}
        </Button>
        {sentTo ? (
          <Button type="button" variant="ghost" onClick={changeEmail} disabled={pending}>
            Use a different email
          </Button>
        ) : null}
      </FieldGroup>
    </form>
  );
}
