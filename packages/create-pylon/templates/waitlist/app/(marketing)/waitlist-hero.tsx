"use client";

import { useEffect, useRef, useState, type FormEvent } from "react";
import { db, callFn } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { CircleCheck } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import type { WaitlistConfig } from "@/lib/site.config";
import { normalizeEmail } from "@/lib/email";
import { requestDemoSignups } from "@/lib/seed-demo";
import { publicCount } from "@/lib/stats";

// The two client islands on the landing page: the email-capture form (in the
// hero) and the LIVE signup count (in the hero, under the form). The count is a live
// `db.useQuery("WaitlistStat")` over the public, PII-free aggregate row, so
// the moment anyone (this tab or another) submits an email, joinWaitlist
// updates that row and the new count syncs to every open tab through the
// replica. No refresh, no polling.
//
// The signup form (joinWaitlist) is a public mutation, so it works for any
// anonymous visitor. The count needs a live sync connection, so it's wrapped
// in <EnsureGuest>, which mints an anonymous guest session on first load. That
// session holds no PII, and the Signup table stays unreadable to it; the page
// only ever reads the aggregate count, never an email.

/* ----------------------------- signup form ---------------------------- */

export function SignupForm({
  hero,
  showCountNote,
}: {
  hero: WaitlistConfig["hero"];
  showCountNote: boolean;
}) {
  const [email, setEmail] = useState("");
  const [status, setStatus] = useState<"idle" | "sending" | "done">("idle");
  const [alreadyJoined, setAlreadyJoined] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function onSubmit(event: FormEvent) {
    event.preventDefault();
    if (status === "sending") return;
    // noValidate turns off the browser's own bubble, so the form checks the
    // address with the server's rules and shows the error in the field.
    const value = normalizeEmail(email);
    if (!value) {
      setError("Enter a valid email address.");
      return;
    }
    setStatus("sending");
    setError(null);
    try {
      const res = await callFn<{ ok: boolean; alreadyJoined: boolean }>("joinWaitlist", {
        email: value,
      });
      setAlreadyJoined(res.alreadyJoined);
      setStatus("done");
      // The live count updates from the sync push.
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(
        /valid email|INVALID_ARGS/i.test(msg)
          ? "Enter a valid email address."
          : "The request failed. Try again in a moment.",
      );
      setStatus("idle");
    }
  }

  if (status === "done") {
    return (
      <Alert className="border-primary/60 px-4 py-3">
        <CircleCheck className="text-primary" />
        <AlertTitle className="text-[15px]">
          {alreadyJoined ? "You are already on the list." : hero.successMessage}
        </AlertTitle>
        {!alreadyJoined && showCountNote ? (
          <AlertDescription className="font-mono-ui text-xs">
            The count below now includes you.
          </AlertDescription>
        ) : null}
      </Alert>
    );
  }

  return (
    <form onSubmit={onSubmit} noValidate>
      <Field data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor="waitlist-email" className="sr-only">
          Email address
        </FieldLabel>
        <div className="flex flex-col gap-2 sm:flex-row">
          <Input
            id="waitlist-email"
            type="email"
            inputMode="email"
            autoComplete="email"
            value={email}
            onChange={(event) => setEmail(event.target.value)}
            placeholder={hero.emailPlaceholder}
            aria-invalid={error ? true : undefined}
            aria-describedby="waitlist-email-note"
            required
            className="h-11 bg-card px-3.5 text-[15px] sm:flex-1"
          />
          <Button type="submit" disabled={status === "sending"} className="h-11 px-5 text-[15px]">
            {status === "sending" ? "Joining…" : hero.ctaLabel}
          </Button>
        </div>
        {error ? (
          <FieldError id="waitlist-email-note" className="font-mono-ui text-xs">
            {error}
          </FieldError>
        ) : (
          <FieldDescription id="waitlist-email-note" className="font-mono-ui text-xs">
            {hero.formHint}
          </FieldDescription>
        )}
      </Field>
    </form>
  );
}

/* ----------------------------- live count ---------------------------- */

interface WaitlistStatRow {
  id: string;
  count: number;
  updatedAt: string;
}

export function LiveCount({
  importedCount,
  label,
  labelOne,
}: {
  importedCount: number;
  label: string;
  labelOne: string;
}) {
  return (
    <EnsureGuest fallback={null}>
      <LiveCountInner importedCount={importedCount} label={label} labelOne={labelOne} />
    </EnsureGuest>
  );
}

function LiveCountInner({
  importedCount,
  label,
  labelOne,
}: {
  importedCount: number;
  label: string;
  labelOne: string;
}) {
  // Live entity query over the public WaitlistStat row. `db.useQuery` re-renders
  // the instant the row changes, in this tab and every other open tab, because
  // the change syncs through the shared replica.
  const { data, loading } = db.useQuery<WaitlistStatRow>("WaitlistStat");

  // In `pylon dev` an empty waitlist gets demo signups (functions/seedDemo.ts).
  // The call goes out only when the synced list is empty, so a live site with
  // signups never makes it.
  useSeedWhenEmpty(!loading && data.length === 0);

  // Nothing renders until the first sync settles or while the list is empty,
  // so the page never shows a placeholder number or "0 people on the list".
  if (loading) return null;
  const value = publicCount(data, importedCount);
  if (value === 0) return null;
  return <CountView value={value} label={value === 1 ? labelOne : label} />;
}

function useSeedWhenEmpty(empty: boolean) {
  const sent = useRef(false);
  useEffect(() => {
    if (!empty || sent.current) return;
    sent.current = true;
    // The landing page has no toast area. A failed seed leaves the count at
    // zero and logs the reason; the dashboard shows the error in a toast.
    void requestDemoSignups().catch((err: unknown) => console.warn("seedDemo failed", err));
  }, [empty]);
}

function CountView({ value, label }: { value: number; label: string }) {
  const shown = useCountUp(value);
  return (
    <p className="flex items-center gap-3 font-mono-ui text-sm text-muted-foreground">
      <span aria-hidden className="size-2 rounded-full bg-primary" />
      <span className="tabular-nums text-foreground" data-testid="live-count">
        {shown.toLocaleString("en-US")}
      </span>
      <span>{label}</span>
      <span className="text-xs">live</span>
    </p>
  );
}

// Tween the displayed number toward `target` whenever it changes, so a live
// increment counts up instead of snapping. First paint shows the value directly.
function useCountUp(target: number): number {
  const [shown, setShown] = useState(target);
  const fromRef = useRef(target);
  const rafRef = useRef<number | null>(null);

  useEffect(() => {
    const from = fromRef.current;
    if (from === target) return;
    const start = performance.now();
    const duration = 600;
    const step = (now: number) => {
      const t = Math.min(1, (now - start) / duration);
      // easeOutCubic
      const eased = 1 - Math.pow(1 - t, 3);
      const next = Math.round(from + (target - from) * eased);
      setShown(next);
      if (t < 1) {
        rafRef.current = requestAnimationFrame(step);
      } else {
        fromRef.current = target;
      }
    };
    rafRef.current = requestAnimationFrame(step);
    return () => {
      if (rafRef.current != null) cancelAnimationFrame(rafRef.current);
      fromRef.current = target;
    };
  }, [target]);

  return shown;
}
