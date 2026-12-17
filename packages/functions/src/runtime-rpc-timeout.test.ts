// The RPC safety net follows the function's declared `timeout`. With a
// fixed 60s, a `ctx.llm.complete` that ran past 60s failed inside a
// function that declared `timeout: 180`.
import { expect, test } from "bun:test";
import { MAX_TIMER_MS, RPC_TIMEOUT_MS, rpcTimeoutForFunction } from "./rpc-timeout";

test("a function's own timeout widens its RPC safety net", () => {
  expect(rpcTimeoutForFunction(undefined)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(0)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(10)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(180)).toBe(210_000);
});

test("the RPC safety net stays within the setTimeout limit", () => {
  // A larger delay makes setTimeout fire after 1 ms.
  expect(rpcTimeoutForFunction(2_147_484)).toBe(MAX_TIMER_MS);
  expect(rpcTimeoutForFunction(Number.MAX_SAFE_INTEGER)).toBe(MAX_TIMER_MS);
  expect(rpcTimeoutForFunction(2_147_453)).toBe(2_147_483_000);
});
