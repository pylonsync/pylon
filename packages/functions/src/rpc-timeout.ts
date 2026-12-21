/**
 * Upper bound on how long an individual host → TS RPC (e.g. `ctx.db.get`)
 * can wait for a reply. The Rust side enforces its own per-handler timeout
 * (PYLON_FN_CALL_TIMEOUT, default 30s), but if a protocol frame gets
 * truncated or dropped, the awaiting promise would hang forever. This is
 * the safety net.
 *
 * 60s is deliberately longer than the Rust-side call timeout so that the
 * host always gets to time out first (with a meaningful error), not the
 * TS side (with a generic orphaned-rpc error).
 */
export const RPC_TIMEOUT_MS = 60_000;

/**
 * The longest delay `setTimeout` takes. A larger delay runs the timer
 * after 1 ms, so an RPC would reject before its reply could arrive.
 */
export const MAX_TIMER_MS = 2_147_483_647;

/**
 * The RPC safety net for a function that declares `timeout` seconds, in
 * ms: that timeout plus 30s, and never less than the default or more than
 * {@link MAX_TIMER_MS}. With a fixed 60s, one `ctx.llm.complete` that ran
 * past 60s failed even though the function allowed it more time.
 */
export function rpcTimeoutForFunction(timeout: number | undefined): number {
  return typeof timeout === "number" && timeout > 0
    ? rpcTimeoutForHostTimeout(timeout * 1000)
    : RPC_TIMEOUT_MS;
}

/**
 * The RPC safety net for a call whose idle timeout on the host is
 * `timeoutMs` (the call frame's `timeout_ms`): that timeout plus 30s, never
 * less than the default or more than {@link MAX_TIMER_MS}.
 */
export function rpcTimeoutForHostTimeout(timeoutMs: number): number {
  if (!(timeoutMs > 0)) return RPC_TIMEOUT_MS;
  return Math.min(MAX_TIMER_MS, Math.max(RPC_TIMEOUT_MS, timeoutMs + 30_000));
}
