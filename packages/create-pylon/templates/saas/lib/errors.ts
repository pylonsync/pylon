// Error text for the dashboard. A server function fails with a message like
// "LIMIT_REACHED: The free plan allows 3 active projects."; the UI shows the
// part after the code.

/** The server's error message without its `CODE: ` prefix. */
export function errorText(err: unknown): string {
  const msg = err instanceof Error ? err.message : String(err);
  return msg.replace(/^[A-Z_]+:\s*/, "");
}

/** True when the free plan's project cap refused the write. */
export function isLimitError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : String(err);
  return /LIMIT_REACHED/.test(msg) || (err as { code?: string } | null)?.code === "LIMIT_REACHED";
}

/**
 * The billing error to show a customer. Until STRIPE_SECRET_KEY and
 * STRIPE_PRICE_PRO are set, the Stripe actions fail with
 * STRIPE_NOT_CONFIGURED or "plan pro has no monthly priceId". Both mean the
 * Stripe setup is not finished, so the customer sees one general message.
 */
export function billingErrorText(err: unknown): string {
  const msg = err instanceof Error ? err.message : String(err);
  return /not.?configured|STRIPE_NOT_CONFIGURED|no monthly price|priceId/i.test(msg)
    ? "Billing is not available yet. Contact support to set up a plan."
    : errorText(err);
}
