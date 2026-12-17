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
 * The RPC safety net for a function that declares `timeout` seconds, in
 * ms: that timeout plus 30s, and never less than the default. With a fixed
 * 60s, one `ctx.llm.complete` that ran past 60s failed even though the
 * function allowed it more time.
 */
export function rpcTimeoutForFunction(timeout: number | undefined): number {
  return typeof timeout === "number" && timeout > 0
    ? Math.max(RPC_TIMEOUT_MS, timeout * 1000 + 30_000)
    : RPC_TIMEOUT_MS;
}
