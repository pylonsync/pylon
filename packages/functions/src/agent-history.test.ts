import { describe, expect, test } from "bun:test";
import { AGENT_INVOCATION, agent } from "./agent";
import { fitHistory, readRecentTurns } from "./agent-history";
import { registerAgentInternals } from "./agent-internals";
import type { FnDefinition } from "./types";

const user = (content: unknown) => ({ role: "user", content });
const reply = (content: unknown) => ({ role: "assistant", content });
const toolCall = reply([{ type: "tool_use", id: "t", name: "x", input: {} }]);
const toolResult = user([{ type: "tool_result", tool_use_id: "t", content: "r".repeat(50) }]);

describe("the transcript sent to the model", () => {
  test("keeps everything within the limit", () => {
    const all = [user("a"), reply("b"), user("c")];
    expect(fitHistory(all, 100)).toBe(all);
  });

  test("leaves out the oldest complete turns and never splits one", () => {
    const newest = [user("question"), toolCall, toolResult, reply("answer")];
    const all = [user("x".repeat(100)), reply("old"), ...newest];
    expect(fitHistory(all, 170)).toEqual(newest);
    // A tool result never comes first, even when only the end would fit.
    expect(fitHistory(all, 10)).toEqual(newest);
  });

  test("reads only the pages that it needs", async () => {
    const rows = Array.from({ length: 1000 }, (_, i) => ({
      seq: i + 1,
      ...(i % 2 === 0 ? user("q".repeat(100)) : reply("a".repeat(100))),
    }));
    let pages = 0;
    const read = (maxChars: number) =>
      readRecentTurns(async (before, limit) => {
        pages += 1;
        return rows
          .filter((r) => before === null || r.seq < before)
          .reverse()
          .slice(0, limit);
      }, maxChars);
    const recent = await read(6_000);
    expect(pages).toBe(2);
    expect(recent).toEqual(rows.slice(-60));
    expect(await read(1_000_000)).toEqual(rows);
  });
});

function harness(limitOptions: { maxInputChars?: number; maxHistoryChars?: number }) {
  const internals = new Map<string, FnDefinition>();
  registerAgentInternals(internals);
  const queries: Array<Record<string, unknown>> = [];
  const run = { id: "run_1", agent: "agent", status: "completed", userId: "u1", updatedAt: "2026-01-01T00:00:00Z" };
  const messages = Array.from({ length: 200 }, (_, i) => ({
    id: `m${i}`,
    seq: i + 1,
    ...(i % 2 === 0 ? user(`question ${i}`) : reply(`answer ${i}`)),
  }));
  const db = {
    get: async () => run,
    query: async (_entity: string, filter: Record<string, any>) => {
      queries.push(filter);
      return messages
        .filter((m) => filter.seq === undefined || m.seq < filter.seq.$lt)
        .reverse()
        .slice(0, filter.$limit);
    },
    unsafe: { query: async () => [] },
  };
  const sent: Array<Array<{ role: string; content: unknown }>> = [];
  const ctx = {
    auth: { userId: "u1", isAdmin: false, tenantId: null, roles: [] },
    stream: { id: null, write() {}, writeEvent() {} },
    llm: {
      stream: async (req: { messages: typeof messages }) => {
        sent.push([...req.messages]);
        return {
          content: [{ type: "text", text: "done" }],
          stop_reason: "end_turn",
          usage: { input_tokens: 1, output_tokens: 1 },
        };
      },
    },
    runQuery: (name: string, args: Record<string, unknown>) =>
      (internals.get(name)!.handler as any)({ db, auth: ctx.auth }, args),
    runMutation: async (_name: string, args: Record<string, unknown>) =>
      args.op === "drainInput"
        ? { input: [], cancelRequested: false, completed: true }
        : { id: "run_1" },
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
  };
  const def = agent(limitOptions);
  return {
    sent,
    queries,
    ctx,
    call: (args: Record<string, unknown>) => (def.handler as any)(ctx, args),
  };
}

describe("agent() limits", () => {
  test("refuses client input above the limit, and the option changes it", async () => {
    const long = "x".repeat(32 * 1024 + 1);
    const byDefault = harness({});
    await expect(byDefault.call({ input: long })).rejects.toMatchObject({
      code: "AGENT_INPUT_TOO_LONG",
    });
    expect(byDefault.sent).toHaveLength(0);
    await byDefault.call({ input: long.slice(1) });

    const raised = harness({ maxInputChars: 100_000 });
    await raised.call({ input: long });
    expect(raised.sent).toHaveLength(1);
  });

  test("server code can send longer input", async () => {
    const h = harness({});
    (h.ctx as Record<symbol, unknown>)[AGENT_INVOCATION] = { context: null };
    await h.call({ input: "x".repeat(100_000) });
    expect(h.sent).toHaveLength(1);
  });

  test("a continued run sends the newest turns", async () => {
    const h = harness({ maxHistoryChars: 200 });
    await h.call({ runId: "run_1", input: "next" });
    const [messages] = h.sent;
    expect(messages[0].role).toBe("user");
    expect(messages.at(-1)).toEqual({ role: "user", content: "next" });
    expect(messages.length).toBeLessThan(20);
    expect(h.queries).toHaveLength(1);
  });
});
