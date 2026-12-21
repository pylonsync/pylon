import AsyncStorage from "@react-native-async-storage/async-storage";
import {
  replicaOf,
  type ChangeEvent,
  type MutationQueuePersistence,
  type PendingMutation,
  type ReplicaPersistence,
  type ReplicaSnapshot,
  type ReplicaTag,
  type Row,
  type StoredIdentity,
  type SyncCursor,
} from "@pylonsync/sync";

// ---------------------------------------------------------------------------
// AsyncStorage-backed replica persistence
//
// The engine's durable replica on React Native, so a cold launch with no
// network shows the stored rows.
//
// Layout: one JSON blob per entity (`<prefix>:e:<Entity>`), the cursor, and
// the tag. AsyncStorage has no transactions. Every adapter for the same app
// in this process shares one copy of the rows and the tag in memory
// (`ReplicaState`), so the tag is checked against that copy, and writes run
// one at a time in an order that keeps a crash safe:
// - a commit writes the rows, then the cursor, so the cursor is never
//   ahead of the rows;
// - a tag change that deletes the rows deletes the cursor first, then the
//   rows, and writes the new tag last, so rows are never stored under
//   another session's tag.
// ---------------------------------------------------------------------------

const CURSOR_KEY = "cursor";
/** Tags written by older builds: the user only. */
const IDENTITY_KEY = "identity";
/** JSON `StoredIdentity`. */
const SESSION_KEY = "identity-session";

/** The stored replica of one app, shared by its adapters in this process. */
interface ReplicaState {
  /** The stored rows by entity, then id. Read by `open`. */
  mirror: Map<string, Map<string, Row>>;
  /** The stored tag, read by `open`. */
  tag: StoredIdentity | undefined;
  opened: Promise<void> | null;
  /** Writes, one at a time. */
  last: Promise<unknown>;
}

const replicaStates = new Map<string, ReplicaState>();

function replicaState(prefix: string): ReplicaState {
  let state = replicaStates.get(prefix);
  if (!state) {
    state = { mirror: new Map(), tag: undefined, opened: null, last: Promise.resolve() };
    replicaStates.set(prefix, state);
  }
  return state;
}

export class AsyncStorageReplicaPersistence implements ReplicaPersistence {
  private prefix: string;
  private readonly state: ReplicaState;

  private readonly mutations: AsyncStorageMutationPersistence;

  constructor(appName = "default") {
    this.prefix = `pylon:${appName}:replica`;
    this.state = replicaState(this.prefix);
    // Outside the replica prefix: deleting the rows keeps queued writes.
    this.mutations = new AsyncStorageMutationPersistence(`pylon:${appName}:mutations`);
  }

  mutationPersistence(): MutationQueuePersistence {
    return this.mutations;
  }

  private key(suffix: string): string {
    return `${this.prefix}:${suffix}`;
  }

  /** Reads the rows and the tag. Rejects when a stored value cannot be
   *  parsed; a later `open` reads again. */
  open(): Promise<void> {
    const state = this.state;
    state.opened ??= this.read().catch((err) => {
      state.opened = null;
      throw err;
    });
    return state.opened;
  }

  private async read(): Promise<void> {
    const allKeys = await AsyncStorage.getAllKeys();
    const entityKeys = allKeys.filter((k) => k.startsWith(this.key("e:")));
    // Only the surface every async-storage major ships: per-key gets.
    const values = await Promise.all(entityKeys.map((k) => AsyncStorage.getItem(k)));
    const mirror = new Map<string, Map<string, Row>>();
    entityKeys.forEach((k, i) => {
      const v = values[i];
      if (!v) return;
      const rows = new Map<string, Row>();
      for (const r of JSON.parse(v) as Row[]) {
        if (typeof r.id === "string") rows.set(r.id, r);
      }
      mirror.set(k.slice(this.key("e:").length), rows);
    });
    this.state.mirror = mirror;
    this.state.tag = await this.readTag();
  }

  private async readTag(): Promise<StoredIdentity | undefined> {
    const session = await AsyncStorage.getItem(this.key(SESSION_KEY));
    if (session != null) return JSON.parse(session) as StoredIdentity;
    const raw = await AsyncStorage.getItem(this.key(IDENTITY_KEY));
    if (raw == null) return undefined;
    return { userId: raw === "" ? null : raw }; // "" encodes anonymous
  }

  async loadSnapshot(): Promise<ReplicaSnapshot> {
    await this.open();
    await this.state.last;
    const { mirror, tag } = this.state;
    const entities: Record<string, Row[]> = {};
    for (const [entity, rows] of mirror) entities[entity] = [...rows.values()];
    const rawCursor = await AsyncStorage.getItem(this.key(CURSOR_KEY));
    const cursor = rawCursor ? (JSON.parse(rawCursor) as SyncCursor) : null;
    return { entities, cursor, hadCache: mirror.size > 0 || cursor != null, identity: tag };
  }

  async loadIdentity(): Promise<StoredIdentity | undefined> {
    await this.open();
    await this.state.last;
    return this.state.tag;
  }

  saveTag(tag: ReplicaTag, expected: string | null, clearRows: boolean): Promise<boolean> {
    return this.write(expected, async () => {
      const state = this.state;
      if (clearRows) {
        await AsyncStorage.removeItem(this.key(CURSOR_KEY));
        const entities = [...state.mirror.keys()];
        state.mirror.clear();
        for (const entity of entities) await AsyncStorage.removeItem(this.key(`e:${entity}`));
      }
      // Older builds read the user-only key.
      await AsyncStorage.setItem(this.key(IDENTITY_KEY), tag.userId ?? "");
      await AsyncStorage.setItem(this.key(SESSION_KEY), JSON.stringify(tag));
      state.tag = { ...tag };
    });
  }

  commit(replica: string, changes: ChangeEvent[], cursor: SyncCursor | null): Promise<boolean> {
    return this.write(replica, async () => {
      const mirror = this.state.mirror;
      const touched = new Set<string>();
      for (const change of changes) {
        let rows = mirror.get(change.entity);
        if (!rows) mirror.set(change.entity, (rows = new Map()));
        if (change.kind === "delete") rows.delete(change.row_id);
        else if (change.data) rows.set(change.row_id, change.data);
        touched.add(change.entity);
      }
      for (const entity of touched) {
        const rows = mirror.get(entity);
        await AsyncStorage.setItem(this.key(`e:${entity}`), JSON.stringify(rows ? [...rows.values()] : []));
      }
      if (cursor) await AsyncStorage.setItem(this.key(CURSOR_KEY), JSON.stringify(cursor));
    });
  }

  /** Run `apply` after the earlier writes of every adapter for this app
   *  when the stored tag's replica is `replica`. `true` once it finished. A
   *  failed write makes the copy in memory unreliable: it is read again
   *  before the next one. */
  private write(replica: string | null, apply: () => Promise<void>): Promise<boolean> {
    const state = this.state;
    const run = state.last.then(async () => {
      try {
        await this.open();
        if (replicaOf(state.tag) !== replica) return false;
        await apply();
        return true;
      } catch {
        state.opened = null;
        return false;
      }
    });
    state.last = run;
    return run;
  }
}

/**
 * The queued writes, as one JSON array under one key. Each save writes
 * the whole queue. Saves run one at a time, in call order, so an older
 * snapshot never lands after a newer one.
 */
export class AsyncStorageMutationPersistence implements MutationQueuePersistence {
  private last: Promise<void> = Promise.resolve();

  constructor(private readonly key: string) {}

  saveAll(mutations: PendingMutation[]): Promise<void> {
    const json = JSON.stringify(mutations);
    const write = this.last.then(() => AsyncStorage.setItem(this.key, json));
    this.last = write.catch(() => {});
    return write;
  }

  /** Throws when the stored value cannot be read, so the queue keeps
   *  it on disk instead of saving over it. */
  async loadAll(): Promise<PendingMutation[]> {
    await this.last;
    const raw = await AsyncStorage.getItem(this.key);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) {
      throw new Error(`the stored write queue at ${this.key} is not a list`);
    }
    return parsed as PendingMutation[];
  }
}
