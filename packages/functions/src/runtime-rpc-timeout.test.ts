// The RPC safety net follows the function's declared `timeout`. With a
// fixed 60s, a `ctx.llm.complete` that ran past 60s failed inside a
// function that declared `timeout: 180`.
import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { MAX_TIMER_MS, RPC_TIMEOUT_MS, rpcTimeoutForFunction, rpcTimeoutForHostTimeout } from "./rpc-timeout";

const RUNTIME = join(import.meta.dir, "runtime.ts");
const DEFINE = join(import.meta.dir, "index.ts");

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

test("the host's call timeout sets the RPC safety net", () => {
  expect(rpcTimeoutForHostTimeout(0)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForHostTimeout(30_000)).toBe(RPC_TIMEOUT_MS);
  expect(rpcTimeoutForHostTimeout(300_000)).toBe(330_000);
  expect(rpcTimeoutForHostTimeout(Number.MAX_SAFE_INTEGER)).toBe(MAX_TIMER_MS);
});

// The runtime runs as the host runs it. A preload reports each timer of a
// minute or more, so the test sees the limit of the query's db RPC without
// waiting for it.
test("an RPC of a call waits for the call's timeout on the host", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pylon-fn-rpc-timeout-"));
  mkdirSync(join(dir, "functions"));
  writeFileSync(
    join(dir, "functions", "slowRead.ts"),
    `import { query } from ${JSON.stringify(DEFINE)};
export default query({
  args: {},
  auth: "public",
  async handler(ctx) {
    return ctx.db.get("Item", "i1");
  },
});
`,
  );
  writeFileSync(
    join(dir, "timers.ts"),
    `const real = globalThis.setTimeout;
globalThis.setTimeout = ((fn: () => void, ms?: number, ...rest: unknown[]) => {
  if ((ms ?? 0) >= 60_000) process.stdout.write(JSON.stringify({ probe: "timer", ms }) + "\\n");
  return real(fn, ms, ...rest);
}) as typeof setTimeout;
`,
  );
  const proc = Bun.spawn([process.execPath, "--preload", "./timers.ts", RUNTIME, "functions"], {
    cwd: dir,
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  const reader = proc.stdout.getReader();
  const decoder = new TextDecoder();
  let buffered = "";
  let seen: Record<string, unknown>[] = [];
  const until = async (pred: (f: Record<string, unknown>[]) => boolean) => {
    while (!pred(seen)) {
      const { done, value } = await reader.read();
      if (done) break;
      buffered += decoder.decode(value, { stream: true });
      seen = buffered
        .split("\n")
        .filter((l) => l.trim().startsWith("{"))
        .map((l) => JSON.parse(l) as Record<string, unknown>);
    }
  };
  await until((f) => f.some((m) => m.type === "ready"));
  proc.stdin.write(
    JSON.stringify({
      type: "call",
      call_id: "c_long",
      fn_name: "slowRead",
      fn_type: "query",
      args: {},
      auth: { user_id: null, is_admin: false },
      timeout_ms: 300_000,
    }) + "\n",
  );
  proc.stdin.flush();
  await until((f) => f.some((m) => m.probe === "timer"));
  proc.kill();
  expect(seen.filter((m) => m.probe === "timer").map((m) => m.ms)).toEqual([330_000]);
});
