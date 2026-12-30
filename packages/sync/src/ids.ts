// ---------------------------------------------------------------------------
// Pylon-compatible id generation.
//
// IDs are lex-sortable: 32-char hex timestamp (BigInt nanoseconds)
// followed by 8-char hex counter. That contract is what the cursor
// pagination relies on — `WHERE id > '<after>'` returns rows in the
// same order across pages, and a 39-char id never sorts ahead of a
// 40-char id (which would corrupt pagination at the width boundary).
// The digits below a millisecond and the counter are random, so an id
// does not tell what the ids made near it are.
// ---------------------------------------------------------------------------

import type { Storage } from "./storage";

const NANOS_PER_MS = 1_000_000;
/** Ids of one millisecond are this far apart at most. */
const MAX_COUNTER_STEP = 0x1_0000;

/** The last id's parts: its millisecond, the random digits below it, and
 *  its counter. */
let last = { ms: -1, nanos: 0, counter: 0 };

/** A random 32-bit integer. React Native has no Web Crypto unless the app
 *  adds it; `Math.random` stands in there. */
function random32(): number {
  const webCrypto = globalThis.crypto;
  if (typeof webCrypto?.getRandomValues === "function") {
    return webCrypto.getRandomValues(new Uint32Array(1))[0]!;
  }
  return Math.floor(Math.random() * 0x1_0000_0000);
}

/**
 * Mint a Pylon-shaped id (40 hex chars). Used by `SyncEngine.insert`
 * so the optimistic ghost and the canonical row share the exact same
 * id — without this, the server-minted id would replace a `_pending_*`
 * placeholder and the local replica would briefly carry both.
 */
export function generateId(): string {
  // Ids rise in the order they are made, also within one millisecond and
  // when the clock moves back.
  const now = Date.now();
  if (now > last.ms) {
    last = {
      ms: now,
      nanos: random32() % NANOS_PER_MS,
      // The lower half, so the counter has room to rise.
      counter: random32() >>> 1,
    };
  } else {
    const counter = last.counter + 1 + (random32() % MAX_COUNTER_STEP);
    if (counter <= 0xffff_ffff) last.counter = counter;
    else if (last.nanos + 1 < NANOS_PER_MS) {
      last = { ms: last.ms, nanos: last.nanos + 1, counter: random32() >>> 1 };
    } else {
      last = { ms: last.ms + 1, nanos: 0, counter: random32() >>> 1 };
    }
  }
  // BigInt to dodge the 2^53 ceiling: nanoseconds since the epoch bust
  // Number.MAX_SAFE_INTEGER. Hex output is padded to 32 chars so the lex
  // sort behaves at width boundaries.
  const nanos = BigInt(last.ms) * BigInt(NANOS_PER_MS) + BigInt(last.nanos);
  return (
    nanos.toString(16).padStart(32, "0") + last.counter.toString(16).padStart(8, "0")
  );
}

/**
 * Stable client id persisted in storage. Lets the server correlate
 * retries (even when op_id is absent) and attach per-client
 * diagnostics / rate limits.
 */
export function generateClientId(storage: Storage): string {
  const key = "pylon:client_id";
  const existing = storage.get(key);
  if (existing) return existing;
  const fresh = newUuidLike();
  storage.set(key, fresh);
  return fresh;
}

function newUuidLike(): string {
  try {
    if (
      typeof crypto !== "undefined" &&
      typeof crypto.randomUUID === "function"
    ) {
      return crypto.randomUUID();
    }
  } catch {
    /* fall through */
  }
  const rand = Math.random().toString(36).slice(2, 10);
  const t = Date.now().toString(36);
  return `cl_${t}_${rand}`;
}
