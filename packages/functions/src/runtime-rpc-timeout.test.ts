// The RPC safety net follows the function's declared `timeout`. With a
// fixed 60s, a `ctx.llm.complete` that ran past 60s failed inside a
// function that declared `timeout: 180`.
import { expect, test } from "bun:test";
import { RPC_TIMEOUT_MS, rpcTimeoutForFunction } from "./rpc-timeout";

test("a function's own timeout widens its RPC safety net", () => {
  expect(rpcTimeoutForFunction(undefined)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(0)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(10)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForFunction(180)).toBe(210_000);
});
