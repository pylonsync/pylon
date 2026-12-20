// MultiTabOrchestrator — owns the cross-tab coordination protocol.
//
// Responsibilities:
//   - Bring up the BroadcastChannel-backed broker and run the
//     election protocol via `MultiTabBroker`.
//   - Route inbound BroadcastChannel messages through the right hook
//     on the engine OR directly through the SubscriptionCoordinator
//     when the case is purely a subscription concern.
//   - Provide typed broadcast helpers for outbound fanout (applied
//     changes, session updates, reset, mutations, reactive results,
//     binary frames, sub-replay requests).
//
// Why it lives outside the SyncEngine: the engine used to own the
// broker field, the isLeader flag, the 11-case `handleMultiTabMessage`
// switch, and every `broadcastToTabs` call. That bundle is its own
// concern — the cross-tab protocol — and pulling it out lets the
// engine focus on data-plane work (pull / push / reconcile / apply /
// subscribe). The engine still owns the data semantics behind each
// message; the orchestrator just decides "who sees what and when."
//
// Leader/follower bookkeeping: the orchestrator owns `isLeader` and
// notifies the engine via hooks when it flips. The engine keeps a
// mirror flag (`isMultiTabLeader`) so the existing call sites that
// gate on leadership don't need to round-trip into the orchestrator
// for every check.

import { MultiTabBroker } from "./multi-tab";
import type { PendingMutation } from "./mutation-queue";
import type { SubscriptionCoordinator } from "./subscription-coordinator";
import type {
  ChangeEvent,
  ReactiveMessage,
  ResolvedSession,
  Row,
  SyncCursor,
} from "./types";

/** ms the orchestrator waits for the broker's first election to
 *  settle before forcing the leader role if no peer claimed it. */
const ELECTION_SETTLE_MAX_MS = 400;

/** A `reconciled-full` message: the rows a leader fetched to reconcile an
 *  entity that a follower asked for. */
export interface ReconciledFull {
  entity: string;
  /** Every row the fetch returned. */
  rows: Row[];
  /** The fetch stopped at the row cap: rows missing from it may exist. */
  truncated: boolean;
  /** Ids of rows a change event wrote during the fetch. The fetched copy
   *  of these may be older, so a tab leaves them alone. */
  touched: string[];
  tombstoneSeq: number;
  /** The follower requests this answers. */
  requests: string[];
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((v) => typeof v === "string");
}

function parseReconciledFull(msg: Record<string, unknown>): ReconciledFull | null {
  const { entity, rows, truncated, touched, tombstoneSeq, requests } = msg;
  if (
    typeof entity !== "string" ||
    !Array.isArray(rows) ||
    typeof truncated !== "boolean" ||
    !isStringArray(touched) ||
    typeof tombstoneSeq !== "number" ||
    !isStringArray(requests)
  ) {
    return null;
  }
  return { entity, rows: rows as Row[], truncated, touched, tombstoneSeq, requests };
}

/** Hooks the engine registers to receive inbound multi-tab events.
 *  Cases that purely concern subscriptions are NOT routed through
 *  these — the orchestrator dispatches them directly to its
 *  `SubscriptionCoordinator` reference. */
export interface MultiTabOrchestratorHooks {
  /** Initial promotion (first election settles with this tab as
   *  leader). Fired before the engine's start() proceeds past
   *  `initMultiTab()`. */
  onInitialLeader(): void;
  /** Late promotion: the previous leader dropped while we were a
   *  follower. Engine performs recovery (replay subs, pull, drain
   *  the mutation queue, start the transport). */
  onLatePromote(): void;
  /** Demotion: another tab took over as leader. Engine tears down
   *  its transport. */
  onDemote(): void;
  /** Inbound applied-change batch from the current leader. Engine
   *  enqueues for apply with `fromBroadcast: true` so the queue
   *  doesn't re-broadcast. */
  onAppliedReceived(
    changes: ChangeEvent[],
    targetCursor: SyncCursor | undefined,
    logEpoch?: string | null,
  ): void;
  /** Inbound reconcile batch from the current leader. */
  onReconciledReceived(
    entity: string,
    upserts: Row[],
    removalIds: string[],
    tombstoneSeq: number,
  ): void;
  /** Inbound reconcile of an entity a follower asked for: every row the
   *  leader fetched, so each tab compares them with its own replica.
   *  `requests` names the follower requests it answers. */
  onReconciledFullReceived?(full: ReconciledFull): void;
  /** The leader's fetch for the follower requests `requests` failed in a
   *  way a retry would repeat. */
  onReconcileFailedReceived?(entity: string, requests: string[]): void;
  /** Replica reset broadcast from the leader. `wipeMutations` is true
   *  when the reset was an identity flip (drop the outgoing identity's
   *  pending offline writes), false for a same-user 410 RESYNC (keep
   *  them — they survive the snapshot refresh). */
  onResetReceived(wipeMutations: boolean): void;
  /** Resolved session update from the leader, with the leader's tenant
   *  number (`epoch`). Engine funnels through its session chain so
   *  concurrent triggers commit in order. */
  onSessionReceived(resolved: ResolvedSession, epoch?: number): void;
  /** Follower → leader: ops the follower wants pushed, with the tenant
   *  number each was made under (`epochs`, by op id). Only fires when
   *  this tab is leader. */
  onMutationsForwarded(ops: PendingMutation[], epochs?: Record<string, number>): void;
  /** Leader → follower: op_ids the leader has saved in the stored
   *  queue. */
  onMutationsStored(opIds: string[]): void;
  /** Leader → followers: owners the leader gave to forwarded writes that
   *  had none, as [op id, owner] pairs. */
  onMutationsOwned(owners: [string, string | null][]): void;
  /** Follower → leader: the follower's identity changed; read the
   *  session now. */
  onSessionCheckRequested(): void;
  /** Leader → follower: op_ids that were successfully pushed, with the
   *  seq each committed at when the server sent one. */
  onMutationsAcked(opIds: string[], seqs: Record<string, number>): void;
  /** Leader → follower: op_ids that failed server-side validation. */
  onMutationsFailed(
    ops: {
      opId: string;
      error: string;
      code?: string;
      serverSeq?: number;
      serverRow?: Record<string, unknown> | null;
      resyncRequired?: boolean;
    }[],
  ): void;
  /** Leader → followers: the leader completed a pull (see
   *  `SyncEngine.isSynced`). */
  onSyncedReceived(): void;
  /** Follower → leader: a tab that just started asks whether the leader
   *  has synced. */
  onSyncStatusRequested(): void;
  /** Follower → leader: a follower called `syncNow()`. The leader runs
   *  it and answers with `sync-answer` for `request`. */
  onSyncRequested(request: string): void;
  /** Leader → followers: the leader runs the `syncNow()` call `request`. */
  onSyncAccepted(request: string): void;
  /** Leader → followers: the answer to the `syncNow()` call `request`.
   *  `ok` is the leader's result. */
  onSyncAnswered(request: string, ok: boolean): void;
  /** Leader → followers: the leader's push failed transiently and
   *  these op ids stay queued for retry. */
  onMutationsQueued(opIds: string[]): void;
  /** Another tab retried or dismissed these failed writes. */
  onMutationsRemoved(opIds: string[]): void;
  /** Another tab changed the upload queue in storage. */
  onUploadsChanged(): void;
  /** Leader → follower: a binary frame from the WS. Engine routes
   *  to its local binary handlers. */
  onBinaryReceived(bytes: Uint8Array): void;
  /** A peer tab disappeared (broker observed `bye`). Engine and
   *  SubscriptionCoordinator both clean up state for the departed tab. */
  onPeerLeft(tabId: string): void;

  /** Follower → leader: a follower wants to subscribe to a room.
   *  Leader-only. Engine increments the per-room forwarder set and
   *  sends `room-subscribe` to the server if no one else owned it. */
  onRoomSubRegister?(roomId: string, fromTabId: string): void;
  /** Follower → leader: a follower's last room subscriber unmounted.
   *  Leader-only. Engine decrements the forwarder set and sends
   *  `room-unsubscribe` when both the local refcount and the forwarder
   *  set are empty. */
  onRoomSubUnregister?(roomId: string, fromTabId: string): void;
  /** Follower → leader: the follower rejoined a room after a
   *  `NOT_IN_ROOM` error; resend the wire `room-subscribe`. */
  onRoomSubResubscribe?(roomId: string): void;
  /** Leader → followers: a room-snapshot landed on the WS. Followers
   *  apply it to their local room registry so their subscribers fire. */
  onRoomFanoutSnapshot?(roomId: string, members: unknown): void;
  /** Leader → followers: a room-update landed. */
  onRoomFanoutUpdate?(
    roomId: string,
    action: "join" | "leave" | "presence" | "broadcast",
    member: unknown,
    data: unknown,
  ): void;
  /** Leader → followers: the server rejected a room-subscribe. */
  onRoomFanoutError?(roomId: string, error: unknown): void;
  /** New leader → followers: re-forward your locally-wanted room subs.
   *  Triggered alongside CRDT/reactive replay after a leader change. */
  onReplayRoomSubs?(): void;

  /** Follower → leader: a follower's `useQuery` observed an entity.
   *  Leader-only. The leader adds it to its reconcile sweep and fetches
   *  it so a server row the follower never cached is discovered and
   *  broadcast back as a `reconciled` batch. Without this, a follower's
   *  view on a never-cached entity stays empty forever. */
  onEntityObserve?(entity: string, fromTabId: string): void;
  /** Follower → leader: a follower called `reconcile(entities)`. Only the
   *  leader fetches, so it reconciles them and broadcasts the fetched rows
   *  as a `reconciled-full` message that names `request`. Leader-only. */
  onReconcileRequest?(entities: string[], fromTabId: string, request?: string): void;
  /** Follower path: send the reconcile requests that no leader answered
   *  yet to the new leader. */
  onReplayReconcileRequests?(): void;
  /** Follower path: send the `syncNow()` calls that no leader answered
   *  yet to the new leader. */
  onReplaySyncRequests?(): void;
  /** New leader → followers: re-declare your observed entities so the
   *  new leader's reconcile sweep covers them. */
  onReplayObservedEntities?(): void;
  /** New leader → followers: re-forward your pending mutation batch. A
   *  mutation a follower forwarded to a leader that died before acking is
   *  otherwise stranded — the new leader only drains its OWN queue on
   *  promotion, and the other replay hooks cover subs/rooms/entities but
   *  not mutations. op_id makes the re-forward idempotent. */
  onReplayForwardedMutations?(): void;
}

export interface MultiTabOrchestratorConfig {
  /** When false, multi-tab coordination is disabled; this tab acts
   *  as a sole leader. */
  enabled?: boolean;
  /** App name used to derive the BroadcastChannel name. Defaults to
   *  "default" — apps that share an origin can pin their own name
   *  to avoid cross-talk between unrelated installations. */
  appName?: string;
}

export class MultiTabOrchestrator {
  private broker: MultiTabBroker | null = null;
  private _isLeader = false;
  private settled = false;

  constructor(
    private readonly config: MultiTabOrchestratorConfig,
    private readonly subscriptions: SubscriptionCoordinator,
    private readonly hooks: MultiTabOrchestratorHooks,
  ) {}

  // ---- Lifecycle ---------------------------------------------------------

  /** Bring up the broker and run the initial election. Resolves when
   *  the election has settled (either onPromote fired, or the
   *  settle timer expired without a peer claiming leadership).
   *  Returns true if this tab is now the leader. */
  async init(): Promise<boolean> {
    if (this.config.enabled === false) {
      this._isLeader = true;
      this.settled = true;
      this.hooks.onInitialLeader();
      return true;
    }
    if (!MultiTabBroker.available()) {
      this._isLeader = true;
      this.settled = true;
      this.hooks.onInitialLeader();
      return true;
    }
    const channelName = `pylon:${this.config.appName ?? "default"}:multitab`;
    this.broker = new MultiTabBroker();
    await new Promise<void>((resolve) => {
      const finish = () => {
        if (this.settled) return;
        this.settled = true;
        resolve();
      };
      this.broker!.start(channelName, {
        onPromote: () => {
          this._isLeader = true;
          if (!this.settled) {
            // Initial promotion fired before the settle timer — the
            // engine's start() proceeds straight into the leader path.
            this.hooks.onInitialLeader();
            finish();
          } else {
            // Late promotion: the previous leader dropped after our
            // initial settle. Engine recovers (pull, replay subs,
            // drain queued mutations, start transport).
            this.hooks.onLatePromote();
          }
        },
        onDemote: () => {
          this._isLeader = false;
          this.hooks.onDemote();
        },
        onAppMessage: (payload, from) =>
          this.handleMessage(payload, from.tabId),
        onLeave: (tabId) => {
          // Drop forwarded-sub state for the departed tab AND notify
          // the engine in case it wants to do anything else (the
          // engine's current hook just delegates to subscriptions,
          // but the seam is here for future cleanup needs).
          if (this._isLeader) this.subscriptions.scrubPeer(tabId);
          this.hooks.onPeerLeft(tabId);
        },
      });
      // Bound the settle wait: if no peer claims leader within the
      // election window, this tab takes the role.
      setTimeout(() => {
        if (this.settled) return;
        if (this.broker!.isLeader()) {
          this._isLeader = true;
          this.hooks.onInitialLeader();
        }
        finish();
      }, ELECTION_SETTLE_MAX_MS);
    });
    return this._isLeader;
  }

  stop(): void {
    if (this.broker) {
      this.broker.stop();
      this.broker = null;
    }
  }

  // ---- Predicates --------------------------------------------------------

  isLeader(): boolean {
    return this._isLeader;
  }

  // ---- Outbound broadcasts ----------------------------------------------

  /** No-op when the broker isn't running. The engine uses this for
   *  envelope shapes the orchestrator doesn't have first-class
   *  helpers for (currently none — kept as an escape hatch). */
  broadcastRaw(payload: unknown): void {
    this.broker?.broadcastApp(payload);
  }

  broadcastApplied(
    changes: ChangeEvent[],
    targetCursor?: SyncCursor,
    logEpoch?: string | null,
  ): void {
    this.broadcastRaw({
      type: "applied",
      changes,
      targetCursor,
      ...(logEpoch !== undefined ? { logEpoch } : {}),
    });
  }

  broadcastReconciled(
    entity: string,
    upserts: Row[],
    removalIds: string[],
    tombstoneSeq: number,
  ): void {
    this.broadcastRaw({
      type: "reconciled",
      entity,
      upserts,
      removalIds,
      tombstoneSeq,
    });
  }

  broadcastReset(wipeMutations: boolean): void {
    this.broadcastRaw({ type: "reset", wipeMutations });
  }

  broadcastSession(resolved: ResolvedSession): void {
    this.broadcastRaw({ type: "session", resolved });
  }

  /** Follower → leader: forward our pending batch. The leader's
   *  engine handles it via `onMutationsForwarded`. */
  forwardMutations(ops: PendingMutation[]): void {
    this.broadcastRaw({ type: "mutations", ops });
  }

  /** Leader → followers: applied op_ids. Followers mark applied + clear. */
  broadcastMutationsAcked(opIds: string[]): void {
    this.broadcastRaw({ type: "mutations-acked", opIds });
  }

  /** Leader → followers: per-op failures with error strings. */
  broadcastMutationsFailed(
    ops: {
      opId: string;
      error: string;
      code?: string;
      serverSeq?: number;
      serverRow?: Record<string, unknown> | null;
      resyncRequired?: boolean;
    }[],
  ): void {
    this.broadcastRaw({ type: "mutations-failed", ops });
  }

  /** Leader → followers: a reactive-result / reactive-error landed on
   *  the WS. Routed by sub_id to whatever tab owns the local handler. */
  broadcastReactiveMessage(sub_id: string, payload: ReactiveMessage): void {
    this.broadcastRaw({ type: "reactive-msg", sub_id, payload });
  }

  /** Leader → followers: a binary CRDT frame from the WS. Only
   *  meaningful when at least one follower has forwarded a CRDT
   *  sub — caller (engine) gates on `subscriptions.hasCrdtForwarders()`. */
  broadcastBinary(bytes: Uint8Array): void {
    this.broadcastRaw({ type: "binary", bytes });
  }

  /** New leader → followers: re-forward your active sub-registers. */
  requestSubReplay(): void {
    this.broadcastRaw({ type: "request-sub-replay" });
  }

  // ---- Inbound dispatch --------------------------------------------------

  /** Public for tests + future debugging. Drives the same path the
   *  BroadcastChannel's onmessage hits, so a test can simulate any
   *  inbound envelope without standing up a real channel. The engine
   *  itself never calls this directly — it goes through the broker. */
  handleMessage(payload: unknown, fromTabId: string): void {
    if (!payload || typeof payload !== "object") return;
    const msg = payload as { type?: string } & Record<string, unknown>;
    switch (msg.type) {
      case "applied": {
        const changes = msg.changes as ChangeEvent[] | undefined;
        const targetCursor = msg.targetCursor as SyncCursor | undefined;
        const logEpoch =
          msg.logEpoch === null || typeof msg.logEpoch === "string"
            ? msg.logEpoch
            : undefined;
        if (Array.isArray(changes) || targetCursor || logEpoch !== undefined) {
          this.hooks.onAppliedReceived(changes ?? [], targetCursor, logEpoch);
        }
        break;
      }
      case "reconciled": {
        const entity = msg.entity as string | undefined;
        const upserts = msg.upserts as Row[] | undefined;
        const removalIds = msg.removalIds as string[] | undefined;
        const tombstoneSeq = msg.tombstoneSeq as number | undefined;
        if (
          typeof entity === "string" &&
          Array.isArray(upserts) &&
          Array.isArray(removalIds) &&
          typeof tombstoneSeq === "number"
        ) {
          this.hooks.onReconciledReceived(
            entity,
            upserts,
            removalIds,
            tombstoneSeq,
          );
        }
        break;
      }
      case "reset": {
        this.hooks.onResetReceived(msg.wipeMutations === true);
        break;
      }
      case "session": {
        const resolved = msg.resolved as ResolvedSession | undefined;
        const epoch = typeof msg.epoch === "number" ? msg.epoch : undefined;
        if (resolved) this.hooks.onSessionReceived(resolved, epoch);
        break;
      }
      case "mutations": {
        // Follower → leader. Only the leader acts on these.
        if (!this._isLeader) return;
        const ops = msg.ops as PendingMutation[] | undefined;
        const epochs =
          msg.epochs !== null && typeof msg.epochs === "object"
            ? (msg.epochs as Record<string, number>)
            : undefined;
        if (Array.isArray(ops)) this.hooks.onMutationsForwarded(ops, epochs);
        break;
      }
      case "mutations-stored": {
        const opIds = msg.opIds as string[] | undefined;
        if (Array.isArray(opIds)) this.hooks.onMutationsStored(opIds);
        break;
      }
      case "mutations-owned": {
        // Leader → followers.
        if (this._isLeader) return;
        const owners = msg.owners;
        if (
          Array.isArray(owners) &&
          owners.every(
            (pair) =>
              Array.isArray(pair) &&
              pair.length === 2 &&
              typeof pair[0] === "string" &&
              (pair[1] === null || typeof pair[1] === "string"),
          )
        ) {
          this.hooks.onMutationsOwned(owners as [string, string | null][]);
        }
        break;
      }
            case "session-check": {
        if (!this._isLeader) return;
        this.hooks.onSessionCheckRequested();
        break;
      }
      case "mutations-acked": {
        const opIds = msg.opIds as string[] | undefined;
        // Absent from older tabs: their writes stop being shown at once.
        const seqs =
          msg.seqs && typeof msg.seqs === "object" ? (msg.seqs as Record<string, number>) : {};
        if (Array.isArray(opIds)) this.hooks.onMutationsAcked(opIds, seqs);
        break;
      }
      case "mutations-failed": {
        const ops = msg.ops as
          | {
              opId: string;
              error: string;
              code?: string;
              serverSeq?: number;
              serverRow?: Record<string, unknown> | null;
              resyncRequired?: boolean;
            }[]
          | undefined;
        if (Array.isArray(ops)) this.hooks.onMutationsFailed(ops);
        break;
      }
      case "synced": {
        this.hooks.onSyncedReceived();
        break;
      }
      case "sync-status-request": {
        if (!this._isLeader) return;
        this.hooks.onSyncStatusRequested();
        break;
      }
      case "sync-request": {
        // Follower → leader.
        if (!this._isLeader) return;
        if (typeof msg.request === "string") this.hooks.onSyncRequested(msg.request);
        break;
      }
      case "sync-accepted": {
        if (this._isLeader) return;
        if (typeof msg.request === "string") this.hooks.onSyncAccepted(msg.request);
        break;
      }
      case "sync-answer": {
        // Leader → followers. A leader ignores an answer from the previous
        // leader that arrived after this tab took over.
        if (this._isLeader) return;
        if (typeof msg.request === "string" && typeof msg.ok === "boolean") {
          this.hooks.onSyncAnswered(msg.request, msg.ok);
        }
        break;
      }
      case "mutations-queued": {
        const opIds = msg.opIds as string[] | undefined;
        if (Array.isArray(opIds)) this.hooks.onMutationsQueued(opIds);
        break;
      }
      case "uploads-changed": {
        this.hooks.onUploadsChanged();
        break;
      }
      case "mutations-removed": {
        const opIds = msg.opIds as string[] | undefined;
        if (Array.isArray(opIds)) this.hooks.onMutationsRemoved(opIds);
        break;
      }
      case "sub-register": {
        // Follower → leader. Leader-only — no work to do on a follower
        // because it can't act on a peer's request.
        if (!this._isLeader) return;
        this.subscriptions.handleForwardedRegister(msg, fromTabId);
        break;
      }
      case "sub-unregister": {
        if (!this._isLeader) return;
        this.subscriptions.handleForwardedUnregister(msg, fromTabId);
        break;
      }
      case "reactive-msg": {
        const sub_id = msg.sub_id as string;
        const payload = msg.payload as ReactiveMessage;
        this.subscriptions.handleReactiveMessage(sub_id, payload);
        break;
      }
      case "binary": {
        const bytes = msg.bytes as Uint8Array | undefined;
        if (bytes instanceof Uint8Array) this.hooks.onBinaryReceived(bytes);
        break;
      }
      case "request-sub-replay": {
        // Followers respond. A leader receiving its own broadcast (or
        // an old broadcast post-promotion) ignores — its serverSubs
        // already has the bundle.
        if (this._isLeader) return;
        this.subscriptions.replayForwardedSubs();
        // Followers also re-forward their active room subscriptions
        // so the new leader can rebuild its forwarder sets and resend
        // `room-subscribe` on the WS.
        this.hooks.onReplayRoomSubs?.();
        // ...and re-declare observed entities so the new leader's
        // reconcile sweep covers them.
        this.hooks.onReplayObservedEntities?.();
        // ...and re-forward any pending mutations. A mutation forwarded to
        // a now-dead leader (which never acked) is otherwise stranded as an
        // optimistic ghost until this follower's next write — the new
        // leader only drained its own queue on promotion.
        this.hooks.onReplayForwardedMutations?.();
        // ...and ask again for reconciles the previous leader did not
        // answer before it closed.
        this.hooks.onReplayReconcileRequests?.();
        // ...and the syncNow() calls it did not answer.
        this.hooks.onReplaySyncRequests?.();
        break;
      }
      case "entity-observe": {
        // Follower → leader. Leader-only — a follower receiving this
        // (own broadcast echo, or stale leader transition) ignores.
        if (!this._isLeader) return;
        const entity = msg.entity as string | undefined;
        if (typeof entity === "string") {
          this.hooks.onEntityObserve?.(entity, fromTabId);
        }
        break;
      }
      case "reconcile-request": {
        // Follower → leader. Leader-only — a follower receiving this
        // (own broadcast echo, or stale leader transition) ignores.
        if (!this._isLeader) return;
        const entities = msg.entities;
        const request = typeof msg.request === "string" ? msg.request : undefined;
        if (Array.isArray(entities) && entities.length > 0 && entities.every((e) => typeof e === "string")) {
          this.hooks.onReconcileRequest?.(entities as string[], fromTabId, request);
        }
        break;
      }
      case "reconciled-full": {
        // Leader → followers. A leader ignores it (a message from the
        // previous leader that arrived after this tab took over).
        if (this._isLeader) return;
        const full = parseReconciledFull(msg);
        if (full) this.hooks.onReconciledFullReceived?.(full);
        break;
      }
      case "reconcile-failed": {
        // Leader → followers.
        if (this._isLeader) return;
        if (typeof msg.entity === "string" && isStringArray(msg.requests)) {
          this.hooks.onReconcileFailedReceived?.(msg.entity, msg.requests);
        }
        break;
      }
      case "room-sub-register": {
        // Follower → leader. Leaders only — a follower receiving this
        // (own broadcast echo, or stale leader transition) ignores.
        if (!this._isLeader) return;
        const room = msg.room as string | undefined;
        if (typeof room === "string") {
          this.hooks.onRoomSubRegister?.(room, fromTabId);
        }
        break;
      }
      case "room-sub-resubscribe": {
        if (!this._isLeader) return;
        const room = msg.room as string | undefined;
        if (typeof room === "string") this.hooks.onRoomSubResubscribe?.(room);
        break;
      }
      case "room-sub-unregister": {
        if (!this._isLeader) return;
        const room = msg.room as string | undefined;
        if (typeof room === "string") {
          this.hooks.onRoomSubUnregister?.(room, fromTabId);
        }
        break;
      }
      case "room-fanout-snapshot": {
        // Leader → follower. Leader ignores its own echo.
        if (this._isLeader) return;
        const room = msg.room as string | undefined;
        const members = msg.members;
        if (typeof room === "string") {
          this.hooks.onRoomFanoutSnapshot?.(room, members);
        }
        break;
      }
      case "room-fanout-update": {
        if (this._isLeader) return;
        const room = msg.room as string | undefined;
        const action = msg.action as
          | "join"
          | "leave"
          | "presence"
          | "broadcast"
          | undefined;
        if (typeof room === "string" && action) {
          this.hooks.onRoomFanoutUpdate?.(room, action, msg.member, msg.data);
        }
        break;
      }
      case "room-fanout-error": {
        if (this._isLeader) return;
        const room = msg.room as string | undefined;
        const error = msg.error;
        if (typeof room === "string") {
          this.hooks.onRoomFanoutError?.(room, error);
        }
        break;
      }
    }
  }
}
