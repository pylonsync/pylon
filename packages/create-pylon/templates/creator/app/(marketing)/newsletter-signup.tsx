"use client";

import { useEffect, useRef } from "react";
import { db, callFn } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import type { CreatorConfig } from "@/lib/site.config";
import { callOptional } from "@/lib/optional-call";
import { publicCount } from "@/lib/stats";
import { SubscribeForm } from "@/components/newsletter/subscribe-form";
import { SubscriberCount } from "@/components/newsletter/subscriber-count";

// The newsletter signup: email capture and a LIVE subscriber counter. This is
// the realtime proof: the counter is a live `db.useQuery("SubscriberCount")`
// over the public, PII-free aggregate row, so when anyone (this tab or
// another) subscribes, `subscribe` updates that row and the new count syncs to
// every open tab. No refresh.
//
// The form (subscribe) is a public mutation, so it works for any anonymous
// visitor. The counter needs a live sync connection, so it's wrapped in
// <EnsureGuest>, which mints an anonymous guest session. It holds no PII, and
// the Subscriber table stays unreadable to it: only the aggregate count leaves.

type Props = { newsletter: CreatorConfig["newsletter"] };

export function NewsletterSignup({ newsletter }: Props) {
  return (
    <div className="flex flex-col gap-3">
      <SubscribeForm
        ctaLabel={newsletter.ctaLabel}
        placeholder={newsletter.emailPlaceholder}
        successMessage={newsletter.successMessage}
        onSubscribe={subscribe}
      />
      <LiveCounter
        importedCount={newsletter.importedCount}
        label={newsletter.counterLabel}
        labelOne={newsletter.counterLabelOne}
      />
    </div>
  );
}

async function subscribe(email: string) {
  try {
    const res = await callFn<{ ok: boolean; alreadyJoined: boolean }>("subscribe", { email });
    return { alreadyJoined: res.alreadyJoined };
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    throw new Error(
      /valid email|INVALID_ARGS/i.test(msg)
        ? "Enter a valid email address."
        : "Something went wrong. Try again in one minute.",
    );
  }
}

interface SubscriberCountRow {
  id: string;
  count: number;
}

type CounterProps = { importedCount: number; label: string; labelOne: string };

export function LiveCounter(props: CounterProps) {
  return (
    <EnsureGuest fallback={null}>
      <LiveCounterInner {...props} />
    </EnsureGuest>
  );
}

function LiveCounterInner({ importedCount, label, labelOne }: CounterProps) {
  const { data, loading } = db.useQuery<SubscriberCountRow>("SubscriberCount");

  // In `pylon dev` an empty list gets demo subscribers (functions/seedDemo.ts).
  // The call goes out only when the synced count is empty, so a live site with
  // subscribers never makes it.
  const empty = !loading && data.length === 0;
  const sent = useRef(false);
  useEffect(() => {
    if (!empty || sent.current) return;
    sent.current = true;
    // A visitor has no toast here, so a failure goes to the console.
    callOptional(() => callFn("seedDemo", {})).catch((error) => console.error("The demo subscribers did not load.", error));
  }, [empty]);

  if (loading) return null;
  const value = publicCount(data, importedCount);
  // A new newsletter has no subscribers yet; show nothing rather than "0".
  if (value === 0) return null;
  return <SubscriberCount value={value} label={value === 1 ? labelOne : label} />;
}
