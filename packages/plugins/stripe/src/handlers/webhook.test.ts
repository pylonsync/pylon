import { expect, test } from "bun:test";

import { validateArgs } from "@pylonsync/functions";

import type { StripeConfig } from "../types";
import { internalHandlers } from "./queries";
import { stripeWebhookHandler } from "./webhook";

// Regression for the high-severity "billing silently never syncs" bug: Stripe
// POSTs the webhook anonymously, so the handler MUST declare auth:"public".
// With the default auth:"user", every delivery to /api/fn/stripeWebhook is
// rejected with 401 AUTH_REQUIRED before the signature check runs, so no
// subscription/credit row is ever written. The signature verification inside
// the handler (STRIPE_WEBHOOK_SECRET) is the real auth boundary, not a session.
test("stripeWebhookHandler is public (Stripe POSTs anonymously)", () => {
  const cfg = {
    referenceType: "org",
    plans: [],
  } as unknown as StripeConfig;

  const handler = stripeWebhookHandler(cfg);
  expect(handler.auth).toBe("public");
});

// The webhook writes through ctx.runMutation, and the server checks those
// args against the internal mutation's validator (validateArgs). A Stripe
// subscription with no trial, no cancellation, no period end and no matching
// plan sends null for those fields.
test("a subscription event's upsert passes the upsert mutation's validator", async () => {
  const secret = "whsec_test_secret_value";
  const cfg = {
    referenceType: "org",
    plans: [],
    getWebhookSecret: () => secret,
  } as unknown as StripeConfig;
  const internals = internalHandlers(cfg) as Record<string, { args: Parameters<typeof validateArgs>[1] }>;
  const body = JSON.stringify({
    id: "evt_1",
    type: "customer.subscription.created",
    data: {
      object: {
        id: "sub_1",
        customer: "cus_1",
        status: "active",
        cancel_at_period_end: false,
        canceled_at: null,
        trial_end: null,
        items: { data: [{ quantity: 1, price: { id: "price_unknown" } }] },
      },
    },
  });
  const ts = Math.floor(Date.now() / 1000);
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const mac = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${ts}.${body}`));
  const sig = [...new Uint8Array(mac)].map((b) => b.toString(16).padStart(2, "0")).join("");

  const errors: string[] = [];
  const upserts: Record<string, unknown>[] = [];
  const ctx = {
    env: {},
    request: { headers: { "stripe-signature": `t=${ts},v1=${sig}` }, rawBody: body },
    error: (code: string, message: string) => new Error(`${code}: ${message}`),
    runQuery: async () => ({ id: "org_1" }),
    runMutation: async (name: string, args: Record<string, unknown>) => {
      errors.push(...validateArgs(args, internals[name]!.args).errors);
      upserts.push(args);
      return { applied: true, conflict: false };
    },
  };
  const handler = stripeWebhookHandler(cfg) as unknown as {
    handler: (ctx: unknown, args: Record<string, never>) => Promise<unknown>;
  };
  await handler.handler(ctx, {});
  expect(upserts).toHaveLength(1);
  expect(upserts[0]).toMatchObject({ currentPeriodEnd: null, canceledAt: null, trialEnd: null, limits: null });
  expect(errors).toEqual([]);
});
