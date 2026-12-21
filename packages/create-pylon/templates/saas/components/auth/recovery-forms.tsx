"use client";

import { useState, type FormEvent } from "react";
import { AlertCircle, MailCheck } from "lucide-react";
import { Link } from "@pylonsync/react";
import { persistSession } from "@pylonsync/client";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { postJson } from "./post-json";

/**
 * /forgot-password: asks for a reset email. It always says the email is on
 * its way, so the form does not show whether an address has an account.
 */
export function ForgotPasswordForm() {
  const [email, setEmail] = useState("");
  const [sent, setSent] = useState(false);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    setPending(true);
    setError(null);
    try {
      await postJson("/api/auth/password/reset/request", { email });
      setSent(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "The email was not sent. Try again.");
    } finally {
      setPending(false);
    }
  }

  if (sent) {
    return (
      <Alert>
        <MailCheck />
        <AlertTitle>Check your email</AlertTitle>
        <AlertDescription>
          If {email} has an account, a reset link is on its way. The link expires in one hour.
        </AlertDescription>
      </Alert>
    );
  }
  return (
    <form onSubmit={onSubmit} className="grid gap-4">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="reset-email">Email</FieldLabel>
          <Input
            id="reset-email"
            type="email"
            required
            autoComplete="email"
            placeholder="you@company.com"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
          />
        </Field>
      </FieldGroup>
      <Button type="submit" size="lg" className="w-full" disabled={pending}>
        {pending ? "Sending…" : "Send reset link"}
      </Button>
      {error ? <ErrorAlert message={error} /> : null}
      <p className="text-center text-sm text-muted-foreground">
        <Link href="/login" className="underline underline-offset-2 hover:text-foreground">
          Back to sign in
        </Link>
      </p>
    </form>
  );
}

/** /reset-password?token=…: sets a new password and signs in. */
export function ResetPasswordForm({ token }: { token: string }) {
  const [password, setPassword] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    setPending(true);
    setError(null);
    try {
      const data = await postJson<{ token?: string; user_id?: string }>("/api/auth/password/reset/complete", {
        token,
        newPassword: password,
      });
      if (typeof data.token === "string") {
        persistSession({ token: data.token, user_id: data.user_id ?? "" });
        window.location.assign("/dashboard");
        return;
      }
      window.location.assign("/login?reset=1");
    } catch (err) {
      setError(err instanceof Error ? err.message : "This link does not work now. Ask for a new link.");
      setPending(false);
    }
  }

  if (!token) {
    return (
      <Alert variant="destructive">
        <AlertCircle />
        <AlertTitle>This link has no reset token</AlertTitle>
        <AlertDescription>
          <Link href="/forgot-password">Ask for a new link</Link>.
        </AlertDescription>
      </Alert>
    );
  }
  return (
    <form onSubmit={onSubmit} className="grid gap-4">
      <FieldGroup>
        <Field>
          <FieldLabel htmlFor="new-password">New password</FieldLabel>
          <Input
            id="new-password"
            type="password"
            required
            minLength={10}
            autoComplete="new-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
          <FieldDescription>At least 10 characters.</FieldDescription>
        </Field>
      </FieldGroup>
      <Button type="submit" size="lg" className="w-full" disabled={pending}>
        {pending ? "Saving…" : "Set new password"}
      </Button>
      {error ? <ErrorAlert message={error} /> : null}
    </form>
  );
}

function ErrorAlert({ message }: { message: string }) {
  return (
    <Alert variant="destructive" role="alert">
      <AlertCircle />
      <AlertDescription>{message}</AlertDescription>
    </Alert>
  );
}
