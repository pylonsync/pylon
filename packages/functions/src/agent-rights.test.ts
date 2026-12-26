/**
 * Who may steer and continue an agent run. The loop and its internal
 * functions run against an in-memory store, so the rows they write are the
 * ones the checks read.
 */
import { describe, expect, test } from "bun:test";
import { AGENT_INVOCATION, agent, type AgentDefinition } from "./agent";
import { registerAgentInternals } from "./agent-internals";
import type { FnDefinition } from "./types";

type Row = Record<string, unknown> & { id: string };
type Handler = (ctx: unknown, args: Record<string, unknown>) => Promise<any>;

interface Caller {
  userId: string;
  isAdmin?: boolean;
  tenantId?: string | null;
  roles?: string[];
}

const internals = new Map<string, FnDefinition>();
registerAgentInternals(internals);

function store(opts: { withoutGenerations?: boolean } = {}) {
  const tables = new Map<string, Row[]>();
  let next = 0;
  const rows = (entity: string) => {
    if (opts.withoutGenerations && entity === "_AgentGeneration") {
      throw Object.assign(new Error("no such entity"), { code: "ENTITY_NOT_FOUND" });
    }
    if (!tables.has(entity)) tables.set(entity, []);
    return tables.get(entity)!;
  };
  const ops = {
    async get(entity: string, id: string) {
      return rows(entity).find((r) => r.id === id) ?? null;
    },
    async query(entity: string, filter: Record<string, unknown>) {
      let found = rows(entity).filter((r) =>
        Object.entries(filter).every(([k, v]) => k.startsWith("$") || r[k] === v),
      );
      const order = filter.$order as { seq?: string } | undefined;
      if (order?.seq === "desc") found = found.slice().reverse();
      return found.slice(0, (filter.$limit as number | undefined) ?? found.length);
    },
    async insert(entity: string, data: Record<string, unknown>) {
      const id = `id_${(next += 1)}`;
      rows(entity).push({ ...data, id });
      return id;
    },
    async update(entity: string, id: string, patch: Record<string, unknown>) {
      const row = rows(entity).find((r) => r.id === id);
      if (row) Object.assign(row, patch);
      return Boolean(row);
    },
    async delete(entity: string, id: string) {
      const all = rows(entity);
      const at = all.findIndex((r) => r.id === id);
      if (at >= 0) all.splice(at, 1);
      return at >= 0;
    },
  };
  return { rows, db: { ...ops, unsafe: ops } };
}

/** `turns` runs once per model call; what it returns is the reply. */
function call(
  s: ReturnType<typeof store>,
  def: AgentDefinition,
  caller: Caller,
  args: Record<string, unknown>,
  opts: { server?: { context: unknown }; model?: () => Promise<unknown> } = {},
) {
  const auth = { isAdmin: false, tenantId: null, roles: [], ...caller };
  const run = (name: string, a: Record<string, unknown>) =>
    (internals.get(name)!.handler as unknown as Handler)({ db: s.db, auth }, a);
  const ctx = {
    auth,
    stream: { id: null, write() {}, writeEvent() {} },
    llm: {
      stream: async () =>
        (await opts.model?.()) ?? {
          model: "m",
          content: [{ type: "text", text: "done" }],
          stop_reason: "end_turn",
          usage: { input_tokens: 1, output_tokens: 1 },
        },
    },
    runQuery: run,
    runMutation: run,
    error: (code: string, message: string) => Object.assign(new Error(message), { code }),
    ...(opts.server ? { [AGENT_INVOCATION]: opts.server } : {}),
  };
  return (agent(def).handler as unknown as Handler)(ctx, { ...args, __agentName: "helper" });
}

/** Start a run as `starter` and, while its model call is open, let
 *  `during(runId)` act. */
async function whileRunning(
  s: ReturnType<typeof store>,
  starter: Caller,
  during: (runId: string) => Promise<void>,
  server?: { context: unknown },
  def: AgentDefinition = {},
) {
  let first = true;
  return call(s, def, starter, { input: "go" }, {
    server,
    model: async () => {
      if (!first) return undefined;
      first = false;
      await during(s.rows("AgentRun")[0].id);
      return undefined;
    },
  });
}

describe("steering", () => {
  test("a user steers a run that has only their own rights", async () => {
    const s = store();
    let queued: unknown;
    await whileRunning(s, { userId: "u1", roles: ["member"] }, async (runId) => {
      queued = await call(
        s,
        {},
        { userId: "u1", roles: ["member", "editor"], tenantId: "t1" },
        { input: "and this", runId },
      );
    });
    expect(queued).toMatchObject({ queued: true });
    const texts = s.rows("AgentMessage").map((m) => m.content);
    expect(texts).toContain("and this");
    // Nothing is left behind once the run settled.
    expect(s.rows("_AgentGeneration")).toEqual([]);
  });

  test("the owner cannot steer a run that has admin rights", async () => {
    const s = store();
    await whileRunning(
      s,
      { userId: "u1", isAdmin: true },
      async (runId) => {
        await expect(
          call(s, {}, { userId: "u1" }, { input: "delete it all", runId }),
        ).rejects.toMatchObject({ code: "RUN_BUSY" });
        // An admin can.
        await call(s, {}, { userId: "boss", isAdmin: true }, { input: "go on", runId });
      },
      { context: null },
    );
    const texts = s.rows("AgentMessage").map((m) => m.content);
    expect(texts).not.toContain("delete it all");
    expect(texts).toContain("go on");
  });

  test("a user who lost the role or left the org of a run cannot steer it", async () => {
    const s = store();
    await whileRunning(
      s,
      { userId: "u1", tenantId: "t1", roles: ["owner"] },
      async (runId) => {
        for (const now of [
          { userId: "u1", tenantId: "t1", roles: ["member"] },
          { userId: "u1", tenantId: "t2", roles: ["owner"] },
          { userId: "u1" },
        ]) {
          await expect(call(s, {}, now, { input: "x", runId })).rejects.toMatchObject({
            code: "RUN_BUSY",
          });
        }
      },
    );
  });

  test("a live run with unknown rights takes no text from a user", async () => {
    const s = store({ withoutGenerations: true });
    const result = await whileRunning(s, { userId: "u1" }, async (runId) => {
      await expect(
        call(s, {}, { userId: "u1" }, { input: "x", runId }),
      ).rejects.toMatchObject({ code: "RUN_BUSY" });
    });
    expect(result.text).toBe("done");
  });

  /** The transcript after `next` continues a run of `first` that failed with
   *  "left over" in its queue. */
  async function continuedAfterFailure(
    first: Caller,
    next: Caller,
    change?: (s: ReturnType<typeof store>) => void,
  ) {
    const s = store();
    await expect(
      call(s, {}, first, { input: "go" }, {
        model: async () => {
          const runId = s.rows("AgentRun")[0].id;
          await call(s, {}, first, { input: "left over", runId });
          throw new Error("provider down");
        },
      }),
    ).rejects.toThrow("provider down");
    const run = s.rows("AgentRun")[0];
    expect(run.pendingInput).toEqual(["left over"]);
    change?.(s);
    await call(s, {}, next, { input: "next turn", runId: run.id });
    expect(run.pendingInput).toEqual([]);
    return s.rows("AgentMessage").map((m) => m.content);
  }

  const member = { userId: "u1", tenantId: "t1", roles: ["member"] };

  test("text left in the queue reaches a generation with the same or fewer rights", async () => {
    for (const next of [member, { ...member, roles: [] }, { userId: "u1" }]) {
      expect(await continuedAfterFailure(member, next)).toContain("left over");
    }
    const admin = { ...member, isAdmin: true };
    expect(await continuedAfterFailure(admin, member)).toContain("left over");
  });

  test("text left in the queue does not reach a generation with other rights", async () => {
    for (const [first, next] of [
      [member, { ...member, isAdmin: true }],
      [member, { ...member, roles: ["member", "owner"] }],
      [member, { ...member, tenantId: "t2" }],
      [{ userId: "u1" }, { userId: "u1", tenantId: "t1" }],
    ] as [Caller, Caller][]) {
      const texts = await continuedAfterFailure(first, next);
      expect(texts).toContain("next turn");
      expect(texts).not.toContain("left over");
    }
    // The run now belongs to somebody else.
    const moved = await continuedAfterFailure(member, { ...member, userId: "u2" }, (s) => {
      s.rows("AgentRun")[0].userId = "u2";
    });
    expect(moved).not.toContain("left over");
  });

  test("text left in the queue is dropped when its rights are not known", async () => {
    const lost = await continuedAfterFailure(member, member, (s) => {
      s.rows("_AgentGeneration").length = 0;
    });
    expect(lost).not.toContain("left over");
    const older = await continuedAfterFailure(member, member, (s) => {
      s.rows("_AgentGeneration")[0].streamId = "another";
    });
    expect(older).not.toContain("left over");
  });
});

describe("the stored context", () => {
  const context = { projectId: "p1" };
  const started = async (def: AgentDefinition) => {
    const s = store();
    await call(s, def, { userId: "u1" }, { input: "go" }, { server: { context } });
    return { s, runId: s.rows("AgentRun")[0].id };
  };

  test("access is checked again on every continue and every steering message", async () => {
    let member = true;
    const seen: unknown[] = [];
    const def: AgentDefinition = {
      canUseContext: (ctx, run) => {
        seen.push([ctx.auth.userId, run.context]);
        return member;
      },
    };
    const { s, runId } = await started(def);
    expect(seen).toEqual([]);
    await call(s, def, { userId: "u1" }, { input: "more", runId });
    expect(seen).toEqual([["u1", context]]);

    member = false;
    const denied = { code: "RUN_CONTEXT_DENIED" };
    await expect(
      call(s, def, { userId: "u1" }, { input: "more", runId }),
    ).rejects.toMatchObject(denied);
    s.rows("AgentRun")[0].status = "running";
    s.rows("AgentRun")[0].updatedAt = new Date().toISOString();
    await expect(
      call(s, def, { userId: "u1" }, { input: "steer", runId }),
    ).rejects.toMatchObject(denied);
    expect(s.rows("AgentRun")[0].pendingInput).toEqual([]);
  });

  test("without a check only server code and admins continue the run", async () => {
    const { s, runId } = await started({});
    await expect(
      call(s, {}, { userId: "u1" }, { input: "more", runId }),
    ).rejects.toMatchObject({ code: "RUN_CONTEXT_DENIED" });
    await call(s, {}, { userId: "u1" }, { input: "more", runId }, { server: { context: null } });
    await call(s, {}, { userId: "a", isAdmin: true }, { input: "more", runId });
  });
});
