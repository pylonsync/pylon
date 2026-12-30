/**
 * Internal functions backing the `agent()` loop. Registered by the
 * runtime loader only when the app declares at least one agent.
 *
 * Both run under the CALLING user's auth (internal fns inherit the
 * wrapping handler's auth — they are not admin), so every op verifies
 * run ownership itself and stamps identity from `ctx.auth`, never from
 * args. `internal: true` keeps them off the HTTP surface; the
 * `__pylon_` prefix keeps their timeout out of the runner's
 * wedge-probe budget.
 */

import { DEFAULT_MAX_HISTORY_CHARS, readRecentTurns } from "./agent-history";
import type { AuthInfo, FnDefinition, MutationCtx, QueryCtx } from "./types";

interface RunRow {
  id: string;
  agent: string;
  status: string;
  userId: string | null;
  [key: string]: unknown;
}

/** Bounds on the steering queue. A user typing at a busy run must not
 *  be able to grow one row without limit, and the drained text is
 *  replayed into model context, so it is billed. */
const MAX_PENDING_INPUTS = 32;
export const MAX_PENDING_CHARS = 32 * 1024;

/** The rights a run's current generation executes with, one row per run.
 *  The runtime adds this entity next to `AgentRun`; no client can read it.
 *  The loop writes the row when it claims the run and deletes it when the
 *  run settles, so a live run without a matching row has unknown rights. */
const GENERATION = "_AgentGeneration";

/** Error code of a write from a loop that no longer owns its run. */
export const RUN_SUPERSEDED = "RUN_SUPERSEDED";

/** Identifies the loop that claimed a run. */
export interface AgentLoopId {
  generation: string | null;
  streamId: string | null;
  /** The run's `updatedAt` after this loop's last write. */
  updatedAt?: string;
}

/** The version of a run that a continuation read before it claims the run. */
export interface LoadedRun {
  updatedAt: string | null;
  generation: string | null;
}

interface GenerationRow {
  id: string;
  streamId: string | null;
  userId: string | null;
  /** The org the run acts in. Not `tenantId`: a field of that name makes an
   *  entity tenant-scoped, and a caller without an org could not write it. */
  callerTenant: string | null;
  isAdmin: boolean;
  roles: unknown;
}

/** `null` on a server that does not have the entity. */
async function readGeneration(
  ctx: QueryCtx | MutationCtx,
  runId: string,
): Promise<GenerationRow | null> {
  try {
    const rows = await ctx.db.unsafe.query(GENERATION, { runId, $limit: 1 });
    return (rows[0] as unknown as GenerationRow | undefined) ?? null;
  } catch (err) {
    if ((err as { code?: string }).code === "ENTITY_NOT_FOUND") return null;
    throw err;
  }
}

/** Replace the run's row with one for the generation `ctx.auth` starts.
 *  Returns the row's id, which names the generation. */
async function writeGeneration(
  ctx: MutationCtx,
  runId: string,
  streamId: string | null,
  previous: GenerationRow | null,
): Promise<string | null> {
  if (previous) await ctx.db.unsafe.delete(GENERATION, previous.id);
  try {
    return await ctx.db.unsafe.insert(GENERATION, {
      runId,
      streamId,
      userId: ctx.auth.userId ?? null,
      callerTenant: ctx.auth.tenantId ?? null,
      isAdmin: ctx.auth.isAdmin === true,
      roles: ctx.auth.roles ?? [],
    });
  } catch (err) {
    if ((err as { code?: string }).code === "ENTITY_NOT_FOUND") return null;
    throw err;
  }
}

/** Whether a caller has every right the generation has. */
function hasRightsOf(
  auth: Pick<AuthInfo, "userId" | "tenantId" | "roles" | "isAdmin">,
  generation: Omit<GenerationRow, "id" | "streamId">,
): boolean {
  if (auth.isAdmin) return true;
  if (generation.isAdmin || generation.userId !== auth.userId) return false;
  const tenant = generation.callerTenant ?? null;
  if (tenant !== null && tenant !== auth.tenantId) return false;
  const roles = Array.isArray(generation.roles) ? generation.roles : [];
  return roles.every((role) => auth.roles.includes(role));
}

/** Whether text queued on `run` for the generation `previous` may steer one
 *  that `auth` starts: the earlier generation had every right of the new one.
 *  Rights that are not known, or not those of the run's latest generation,
 *  do not count. */
function queueMayCarryOver(
  run: Record<string, unknown>,
  previous: GenerationRow | null,
  auth: AuthInfo,
): boolean {
  if (!previous || (previous.streamId ?? null) !== (run.streamId ?? null)) {
    return false;
  }
  return hasRightsOf(
    {
      userId: previous.userId ?? null,
      tenantId: previous.callerTenant ?? null,
      isAdmin: previous.isAdmin,
      roles: Array.isArray(previous.roles) ? previous.roles : [],
    },
    {
      userId: auth.userId ?? null,
      callerTenant: auth.tenantId ?? null,
      isAdmin: auth.isAdmin === true,
      roles: auth.roles ?? [],
    },
  );
}

function runBusy(message: string): Error {
  const err = new Error(message);
  (err as { code?: string }).code = "RUN_BUSY";
  return err;
}

/** Whether the loop that sent `args` still owns the run. `loop` holds what
 *  its claim got: the generation (`null` on a server without the entity) and
 *  the stream id (`null` when the call does not stream). A later claim
 *  replaces both. */
async function ownsRun(
  ctx: QueryCtx | MutationCtx,
  run: RunRow,
  args: Record<string, unknown>,
): Promise<boolean> {
  const loop = args.loop as AgentLoopId | undefined;
  if (!loop || (loop.streamId ?? null) !== (run.streamId ?? null)) return false;
  const generation = await readGeneration(ctx, run.id);
  return (
    (generation?.id ?? null) === (loop.generation ?? null) &&
    isLatestWriter(run, loop)
  );
}

/** Whether the run is unchanged since the loop's last write. Tells two loops
 *  apart that have neither a generation nor a stream id: a claim takes over
 *  a run only when `updatedAt` is old, and always moves it forward. */
function isLatestWriter(run: RunRow, loop: AgentLoopId): boolean {
  if (loop.generation || loop.streamId) return true;
  return sameTime(run.updatedAt, loop.updatedAt);
}

function sameTime(a: unknown, b: unknown): boolean {
  return Date.parse(String(a)) === Date.parse(String(b));
}

/** Refuse a write from a loop whose run was taken over. */
async function requireOwningLoop(
  ctx: MutationCtx,
  run: RunRow,
  args: Record<string, unknown>,
): Promise<void> {
  if (await ownsRun(ctx, run, args)) return;
  const err = new Error("A newer turn took over this run");
  (err as { code?: string }).code = RUN_SUPERSEDED;
  throw err;
}

function nowIso(): string {
  return new Date().toISOString();
}

/** The steering queue as a string list, tolerating a null/garbled column. */
function pendingInputOf(run: Record<string, unknown>): string[] {
  const raw = run.pendingInput;
  if (!Array.isArray(raw)) return [];
  return raw.filter((v): v is string => typeof v === "string");
}

/** Ownership fence: admins pass; otherwise the run must belong to the
 *  caller. Missing and foreign runs are indistinguishable (NOT_FOUND). */
function requireOwnedRun(
  ctx: QueryCtx | MutationCtx,
  run: Record<string, unknown> | null,
): RunRow {
  const owned =
    run &&
    (ctx.auth.isAdmin ||
      (typeof run.userId === "string" && run.userId === ctx.auth.userId));
  if (!owned) {
    const err = new Error("Run not found");
    (err as { code?: string }).code = "RUN_NOT_FOUND";
    throw err;
  }
  return run as unknown as RunRow;
}

export function registerAgentInternals(
  registry: Map<string, FnDefinition>,
): void {
  registry.set("__pylon_agent_read", {
    type: "query",
    internal: true,
    auth: "user",
    handler: async (ctx: QueryCtx, args: Record<string, unknown>) => {
      const runId = String(args.runId ?? "");
      const run = await ctx.db.get("AgentRun", runId);
      const owned = requireOwnedRun(ctx, run);
      const messages = await readRecentTurns(
        (before, limit) =>
          ctx.db.query("AgentMessage", {
            runId,
            ...(before === null ? {} : { seq: { $lt: before } }),
            $order: { seq: "desc" },
            $limit: limit,
          }) as Promise<Array<Record<string, unknown> & { role: string; content: unknown }>>,
        Number(args.maxHistoryChars) || DEFAULT_MAX_HISTORY_CHARS,
      );
      const generation = await readGeneration(ctx, runId);
      return { run: owned, messages, generation: generation?.id ?? null };
    },
  } as unknown as FnDefinition);

  // Liveness probe for a loop that is mid-turn. Deliberately does NOT
  // load the transcript the way __pylon_agent_read does — the loop
  // calls this on a timer while a tool handler runs, and pulling every
  // message each time would scale the poll cost with the conversation.
  registry.set("__pylon_agent_poll", {
    type: "query",
    internal: true,
    auth: "user",
    handler: async (ctx: QueryCtx, args: Record<string, unknown>) => {
      const run = requireOwnedRun(
        ctx,
        await ctx.db.get("AgentRun", String(args.runId ?? "")),
      );
      return {
        status: run.status,
        cancelRequested: run.cancelRequested === true,
        superseded: !(await ownsRun(ctx, run, args)),
        pending: pendingInputOf(run).length,
      };
    },
  } as unknown as FnDefinition);

  registry.set("__pylon_agent_write", {
    type: "mutation",
    internal: true,
    auth: "user",
    handler: async (ctx: MutationCtx, args: Record<string, unknown>) => {
      const op = String(args.op ?? "");
      // Each write below reads the run and decides from it. One at a time
      // per run, so a claim cannot commit between the two.
      if (op !== "createRun") {
        await ctx.db.advisoryLock(`pylon_agent_run:${String(args.runId ?? "")}`);
      }
      switch (op) {
        case "createRun": {
          // Owner-scoped or nothing: a null-owner row would be
          // invisible to everyone (policies guard with
          // `auth.userId != null`), and before that guard existed it
          // was readable by ANONYMOUS callers (null == null evaluates
          // true in the policy engine). Refuse instead of storing an
          // orphan — cron/system invocations must call the agent under
          // a service user's auth.
          const userId = ctx.auth.userId;
          if (typeof userId !== "string" || userId === "") {
            const err = new Error(
              "Agent runs require a signed-in user; invoke the agent under a service user for system/cron calls",
            );
            (err as { code?: string }).code = "AGENT_REQUIRES_USER";
            throw err;
          }
          const id = await ctx.db.insert("AgentRun", {
            agent: String(args.agent ?? "agent"),
            status: "idle",
            userId,
            title: args.title ?? null,
            streamId: null,
            error: null,
            pendingInput: [],
            cancelRequested: false,
            steps: 0,
            // Only written when present, so an app that declares its own
            // AgentRun without a `context` column keeps working until it
            // uses ctx.agents.run with a context.
            ...(args.context != null ? { context: args.context } : {}),
            createdAt: nowIso(),
            updatedAt: nowIso(),
          });
          return { id };
        }
        case "appendMessage": {
          const runId = String(args.runId ?? "");
          const run = requireOwnedRun(
            ctx,
            await ctx.db.get("AgentRun", runId),
          );
          await requireOwningLoop(ctx, run, args);
          const last = await ctx.db.query("AgentMessage", {
            runId,
            $order: { seq: "desc" },
            $limit: 1,
          });
          const seq =
            last.length > 0 ? (Number(last[0].seq) || 0) + 1 : 1;
          const id = await ctx.db.insert("AgentMessage", {
            runId,
            userId: run.userId,
            seq,
            role: String(args.role ?? "user"),
            content: args.content ?? null,
            createdAt: nowIso(),
          });
          const updatedAt = nowIso();
          await ctx.db.update("AgentRun", runId, { updatedAt });
          return { id, seq, updatedAt };
        }
        case "setStatus": {
          const runId = String(args.runId ?? "");
          const run = requireOwnedRun(ctx, await ctx.db.get("AgentRun", runId));
          // The authoritative claim on the run. A caller that finds
          // the run live queues its message instead of reaching here,
          // so this guards the narrower race: two turns that both read
          // a non-running row and both try to start generating. A
          // "running" row older than staleMs is a dead generation
          // (process crash) and may be taken over.
          if (args.guardNotRunning === true && run.status === "running") {
            const staleMs = Number(args.staleMs) || 0;
            const updatedAt = Date.parse(String(run.updatedAt ?? "")) || 0;
            if (Date.now() - updatedAt < staleMs) {
              throw runBusy(
                "This run is already generating — wait for it to finish",
              );
            }
          }
          const status = String(args.status ?? "idle");
          if (status !== "running") await requireOwningLoop(ctx, run, args);
          const patch: Record<string, unknown> = {
            status,
            updatedAt: nowIso(),
          };
          if (args.error !== undefined) patch.error = args.error;
          if (args.streamId !== undefined) patch.streamId = args.streamId;
          if (args.steps !== undefined) patch.steps = Number(args.steps) || 0;
          if (args.context != null) patch.context = args.context;
          // Claiming the run starts a new generation, which supersedes
          // a cancel left set by one that died before acting on it.
          // Terminal statuses clear it because it has been honoured.
          if (status === "running" || status === "cancelled") {
            patch.cancelRequested = false;
          }
          let generation: string | null = null;
          if (status === "running") {
            const previous = await readGeneration(ctx, runId);
            // The caller read the transcript, and checked who may use its
            // context, before this. All of that must still be current.
            const loaded = args.loaded as LoadedRun | undefined;
            if (
              loaded &&
              (!sameTime(run.updatedAt, loaded.updatedAt) ||
                (previous?.id ?? null) !== loaded.generation)
            ) {
              throw runBusy(
                "Another turn changed this run in the meantime. Send the message again",
              );
            }
            if (
              pendingInputOf(run).length > 0 &&
              !queueMayCarryOver(run, previous, ctx.auth)
            ) {
              patch.pendingInput = [];
            }
            const streamId =
              typeof args.streamId === "string" ? args.streamId : null;
            generation = await writeGeneration(ctx, runId, streamId, previous);
          } else if (status !== "failed" && pendingInputOf(run).length === 0) {
            // While text is queued, the next claim needs to know whose
            // rights it was typed for.
            const previous = await readGeneration(ctx, runId);
            if (previous) await ctx.db.unsafe.delete(GENERATION, previous.id);
          }
          const updated = await ctx.db.update("AgentRun", runId, patch);
          return { updated, generation, updatedAt: patch.updatedAt };
        }
        case "enqueueInput": {
          // Steering: the caller sent a message while a generation was
          // in flight. Queue it on the run instead of refusing it; the
          // loop folds it into the transcript at the next turn
          // boundary, where the message order stays replayable.
          const runId = String(args.runId ?? "");
          const run = requireOwnedRun(ctx, await ctx.db.get("AgentRun", runId));
          const generation = await readGeneration(ctx, runId);
          // The caller saw a live generation and was checked against it.
          // Text queued for one that has ended is never read.
          if (
            run.status !== "running" ||
            (generation?.id ?? null) !== (args.generation ?? null) ||
            (run.streamId ?? null) !== (args.streamId ?? null)
          ) {
            throw runBusy(
              "The turn that was generating has ended. Send the message again",
            );
          }
          // The running loop acts on this text with its own rights, not the
          // caller's, so the caller must have at least those.
          if (
            !ctx.auth.isAdmin &&
            (!generation ||
              (generation.streamId ?? null) !== (run.streamId ?? null) ||
              !hasRightsOf(ctx.auth, generation))
          ) {
            throw runBusy(
              "This run is generating with other access rights. Wait for it to finish",
            );
          }
          const input = String(args.input ?? "");
          if (input === "") {
            const err = new Error("Steering input must not be empty");
            (err as { code?: string }).code = "AGENT_INPUT_REQUIRED";
            throw err;
          }
          const queue = pendingInputOf(run);
          const chars =
            queue.reduce((n, s) => n + s.length, 0) + input.length;
          if (queue.length >= MAX_PENDING_INPUTS || chars > MAX_PENDING_CHARS) {
            const err = new Error(
              "Too much input queued for this run — wait for the agent to catch up",
            );
            (err as { code?: string }).code = "AGENT_INPUT_QUEUE_FULL";
            throw err;
          }
          queue.push(input);
          // Deliberately NOT touching updatedAt: that column is the
          // liveness clock the staleness takeover reads. Bumping it
          // here would let a user typing at a dead generation keep it
          // looking alive forever.
          await ctx.db.update("AgentRun", runId, { pendingInput: queue });
          return { queued: queue.length };
        }
        case "drainInput": {
          // One atomic turn-boundary check: take everything queued,
          // report whether cancel was requested, and (at the terminal
          // boundary) settle the run as completed only if nothing
          // arrived in the meantime. Doing all three in one
          // transaction is what closes the race where a message lands
          // between the last turn and the completed write.
          const runId = String(args.runId ?? "");
          const run = requireOwnedRun(ctx, await ctx.db.get("AgentRun", runId));
          await requireOwningLoop(ctx, run, args);
          const queue = pendingInputOf(run);
          const cancelRequested = run.cancelRequested === true;
          const patch: Record<string, unknown> = { updatedAt: nowIso() };
          if (queue.length > 0) patch.pendingInput = [];
          if (args.steps !== undefined) patch.steps = Number(args.steps) || 0;
          let completed = false;
          if (
            queue.length === 0 &&
            !cancelRequested &&
            args.completeIfEmpty === true
          ) {
            patch.status = "completed";
            completed = true;
            const generation = await readGeneration(ctx, runId);
            if (generation) {
              await ctx.db.unsafe.delete(GENERATION, generation.id);
            }
          }
          await ctx.db.update("AgentRun", runId, patch);
          return {
            input: queue,
            cancelRequested,
            completed,
            updatedAt: patch.updatedAt,
          };
        }
        case "requestCancel": {
          const runId = String(args.runId ?? "");
          const run = requireOwnedRun(ctx, await ctx.db.get("AgentRun", runId));
          const agent = args.agent === undefined ? null : String(args.agent);
          if (agent !== null && run.agent !== agent) {
            const err = new Error(
              `Run ${runId} belongs to agent "${run.agent}"`,
            );
            (err as { code?: string }).code = "AGENT_MISMATCH";
            throw err;
          }
          if (run.status === "running") {
            // A generation is live. Raise the flag and let the loop
            // honour it at its next boundary — it owns the terminal
            // write, so racing it here would garble the transcript.
            // updatedAt stays put so the staleness clock keeps running.
            await ctx.db.update("AgentRun", runId, { cancelRequested: true });
            return { status: "running", accepted: true };
          }
          // Nothing is generating, so there is no loop to honour it:
          // settle terminally and drop anything queued.
          await ctx.db.update("AgentRun", runId, {
            status: "cancelled",
            cancelRequested: false,
            pendingInput: [],
            updatedAt: nowIso(),
          });
          return { status: "cancelled", accepted: true };
        }
        default: {
          const err = new Error(`Unknown agent write op "${op}"`);
          (err as { code?: string }).code = "INVALID_OP";
          throw err;
        }
      }
    },
  } as unknown as FnDefinition);
}
