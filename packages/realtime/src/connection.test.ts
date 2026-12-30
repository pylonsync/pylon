import { afterAll, beforeAll, expect, test } from "bun:test";

import { connectShard, ticketExpired } from "./connection";

const sockets: FakeWebSocket[] = [];
class FakeWebSocket {
  static OPEN = 1;
  readyState = 0;
  binaryType = "blob";
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: ArrayBuffer }) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((e?: { code: number; reason: string }) => void) | null = null;
  constructor(
    readonly url: string,
    readonly protocols?: string[],
  ) {
    sockets.push(this);
  }
  close() {
    this.readyState = 3;
    this.onclose?.();
  }
  /** The server closes the socket with a code and reason. */
  closeFromServer(code: number, reason: string) {
    this.readyState = 3;
    this.onclose?.({ code, reason });
  }
  send() {}
}

const realWebSocket = globalThis.WebSocket;
const realSetTimeout = globalThis.setTimeout;
const delays: number[] = [];
beforeAll(() => {
  globalThis.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
  globalThis.setTimeout = ((fn: () => void, ms: number) => {
    delays.push(ms);
    queueMicrotask(fn);
    return 0;
  }) as unknown as typeof setTimeout;
});
afterAll(() => {
  globalThis.WebSocket = realWebSocket;
  globalThis.setTimeout = realSetTimeout;
});

const settle = () => new Promise((r) => realSetTimeout(r, 0));

test("a ticket function gives each connection attempt a new ticket", async () => {
  let n = 0;
  const errors: string[] = [];
  const client = connectShard("zone", {
    subscriberId: "p1",
    baseUrl: "h",
    ticket: async () => {
      n += 1;
      if (n === 2) throw new Error("ticket service down");
      return `t${n}`;
    },
  });
  client.onError((e) => errors.push(e.message));
  await settle();
  expect(sockets[0].protocols).toEqual(["ticket.t1"]);

  // The socket drops; the next ticket fails, so it retries with backoff.
  sockets[0].close();
  await settle();
  await settle();
  expect(errors).toContain("ticket service down");
  expect(sockets.length).toBe(2);
  expect(sockets[1].protocols).toEqual(["ticket.t3"]);
  expect(delays).toEqual([500, 1000]);
  client.close();
});

test("send returns 0 and sends nothing while the socket is not open", () => {
  const errors: string[] = [];
  const client = connectShard("zone", { subscriberId: "p1", baseUrl: "h", ticket: "fixed" });
  client.onError((e) => errors.push(e.message));
  expect(sockets[sockets.length - 1].protocols).toEqual(["ticket.fixed"]);
  expect(client.send({ a: 1 })).toBe(0);
  expect(errors[0]).toContain("not open");
  client.close();
});

/** A version 2 frame with a JSON payload. */
function jsonFrame(kind: number, tick: number, body: unknown): ArrayBuffer {
  const payload = new TextEncoder().encode(JSON.stringify(body));
  const out = new Uint8Array(18 + payload.length);
  const view = new DataView(out.buffer);
  view.setUint8(0, kind);
  view.setUint8(1, 0);
  view.setUint32(6, tick);
  out.set(payload, 18);
  return out.buffer;
}

test("a transfer frame moves the client to the new shard with the ticket it carries", async () => {
  const asked: string[] = [];
  const client = connectShard<{ zone: string }>("west", {
    subscriberId: "p1",
    baseUrl: "h",
    ticket: (shard) => {
      asked.push(shard);
      return `own-${shard}`;
    },
  });
  const moves: Array<[string, string]> = [];
  const snaps: string[] = [];
  client.onTransfer((to, from) => moves.push([to, from]));
  client.onSnapshot((s) => snaps.push(s.zone));
  await settle();
  const first = sockets[sockets.length - 1];
  expect(first.url).toContain("shard=west");
  expect(first.protocols).toEqual(["ticket.own-west"]);
  first.readyState = 1;
  first.onopen?.();
  first.onmessage?.({ data: jsonFrame(1, 500, { zone: "west" }) });
  expect(client.tick).toBe(500);

  // The server moves the player, then closes.
  first.onmessage?.({ data: jsonFrame(4, 501, { shard: "east", ticket: "from-server" }) });
  expect(client.shardId).toBe("east");
  expect(moves).toEqual([["east", "west"]]);
  expect(client.tick).toBe(-1);
  first.close();
  await settle();

  // At once, to the new shard, with the ticket from the frame.
  const second = sockets[sockets.length - 1];
  expect(second).not.toBe(first);
  expect(second.url).toContain("shard=east");
  expect(second.protocols).toEqual(["ticket.from-server"]);
  expect(delays[delays.length - 1]).toBe(0);
  second.readyState = 1;
  second.onopen?.();
  // The new shard's ticks start low; the client takes them.
  second.onmessage?.({ data: jsonFrame(1, 3, { zone: "east" }) });
  expect(client.tick).toBe(3);
  expect(snaps).toEqual(["west", "east"]);

  // A later reconnect asks the ticket function for the new shard.
  second.close();
  await settle();
  expect(asked).toEqual(["west", "east"]);
  expect(sockets[sockets.length - 1].protocols).toEqual(["ticket.own-east"]);
  client.close();
});

test("an explicit wsUrl follows a transfer", async () => {
  const client = connectShard("west", {
    subscriberId: "p1",
    wsUrl: "ws://h/shard?shard=west&sid=p1&v=2",
  });
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  first.onmessage?.({ data: jsonFrame(4, 9, { shard: "east", ticket: "t" }) });
  first.close();
  await settle();
  expect(sockets[sockets.length - 1].url).toBe("ws://h/shard?shard=east&sid=p1&v=2");
  client.close();
});

test("after a transfer, retries keep the transfer ticket until the new shard sends a frame", async () => {
  const client = connectShard("west", {
    subscriberId: "p1",
    baseUrl: "h",
    ticket: (shard) => `own-${shard}`,
  });
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  first.onmessage?.({ data: jsonFrame(4, 1, { shard: "east", ticket: "from-server" }) });
  first.close();
  await settle();
  // The first attempt at east fails before opening: the retry still uses
  // the server's ticket.
  const failed = sockets[sockets.length - 1];
  expect(failed.protocols).toEqual(["ticket.from-server"]);
  failed.close();
  await settle();
  // Opened, then closed before any frame (the shard refused the ticket, say):
  // still the server's ticket.
  const opened = sockets[sockets.length - 1];
  expect(opened.protocols).toEqual(["ticket.from-server"]);
  opened.readyState = 1;
  opened.onopen?.();
  opened.close();
  await settle();
  const answered = sockets[sockets.length - 1];
  expect(answered.protocols).toEqual(["ticket.from-server"]);
  // A frame from the new shard: the ticket function takes over.
  answered.readyState = 1;
  answered.onopen?.();
  answered.onmessage?.({ data: jsonFrame(1, 2, { zone: "east" }) });
  answered.close();
  await settle();
  expect(sockets[sockets.length - 1].protocols).toEqual(["ticket.own-east"]);
  client.close();
});

test("a fixed ticket names the first shard and is not sent after a transfer", async () => {
  const client = connectShard("west", { subscriberId: "p1", baseUrl: "h", ticket: "for-west" });
  await settle();
  const first = sockets[sockets.length - 1];
  expect(first.protocols).toEqual(["ticket.for-west"]);
  first.readyState = 1;
  first.onopen?.();
  first.onmessage?.({ data: jsonFrame(4, 1, { shard: "east", ticket: "for-east" }) });
  first.close();
  await settle();
  const second = sockets[sockets.length - 1];
  second.readyState = 1;
  second.onopen?.();
  second.close();
  await settle();
  expect(sockets[sockets.length - 1].protocols).toEqual(["ticket.for-east"]);
  client.close();
});

/** A ticket shaped like the server's, expiring at `exp` (Unix seconds). */
function ticketWithExp(exp: number): string {
  const payload = btoa(JSON.stringify({ shard: "east", sid: "p1", exp }))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
  return `v1.${payload}.sig`;
}

test("ticketExpired reads the ticket's exp", () => {
  const now = 1_000_000_000_000;
  expect(ticketExpired(ticketWithExp(now / 1000 + 600), now)).toBe(false);
  expect(ticketExpired(ticketWithExp(now / 1000 - 1), now)).toBe(true);
  // Within the margin counts as expired.
  expect(ticketExpired(ticketWithExp(now / 1000 + 2), now)).toBe(true);
  expect(ticketExpired("not-a-ticket", now)).toBe(false);
});

test("an expired transfer ticket gives way to the ticket function", async () => {
  const client = connectShard("west", {
    subscriberId: "p1",
    baseUrl: "h",
    ticket: (shard) => `own-${shard}`,
  });
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  const stale = ticketWithExp(Math.floor(Date.now() / 1000) - 60);
  first.onmessage?.({ data: jsonFrame(4, 1, { shard: "east", ticket: stale }) });
  first.close();
  await settle();
  expect(sockets[sockets.length - 1].protocols).toEqual(["ticket.own-east"]);
  client.close();
});

test("an expired transfer ticket with a fixed ticket for another shard stops with an error", async () => {
  const client = connectShard("west", { subscriberId: "p1", baseUrl: "h", ticket: "for-west" });
  const errors: string[] = [];
  client.onError((e) => errors.push(e.message));
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  const stale = ticketWithExp(Math.floor(Date.now() / 1000) - 60);
  first.onmessage?.({ data: jsonFrame(4, 1, { shard: "east", ticket: stale }) });
  const before = sockets.length;
  first.close();
  await settle();
  expect(sockets.length).toBe(before);
  expect(errors).toEqual([
    "the ticket for shard east expired before the client reconnected; pass a ticket function to get new ones",
  ]);
  client.close();
});

test("an expired transfer ticket with no ticket option: the client connects with its session", async () => {
  const client = connectShard("west", { subscriberId: "p1", baseUrl: "h", token: "tok" });
  const errors: string[] = [];
  client.onError((e) => errors.push(e.message));
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  const stale = ticketWithExp(Math.floor(Date.now() / 1000) - 60);
  first.onmessage?.({ data: jsonFrame(4, 1, { shard: "east", ticket: stale }) });
  first.close();
  await settle();
  const second = sockets[sockets.length - 1];
  expect(second).not.toBe(first);
  expect(second.url).toContain("shard=east");
  expect(second.protocols).toEqual(["bearer.tok"]);
  expect(errors).toEqual([]);
  client.close();
});

test("the same shard on another machine: reconnect at once, no transfer reported", async () => {
  const client = connectShard("west", { subscriberId: "p1", baseUrl: "h", ticket: "for-west" });
  const moves: string[] = [];
  client.onTransfer((to) => moves.push(to));
  await settle();
  const first = sockets[sockets.length - 1];
  first.readyState = 1;
  first.onopen?.();
  first.onmessage?.({ data: jsonFrame(4, 7, { shard: "west", ticket: "fresh-west" }) });
  first.close();
  await settle();
  const second = sockets[sockets.length - 1];
  expect(second.url).toContain("shard=west");
  expect(second.protocols).toEqual(["ticket.fresh-west"]);
  expect(delays[delays.length - 1]).toBe(0);
  expect(moves).toEqual([]);
  expect(client.shardId).toBe("west");
  client.close();
});

test("an empty transfer ticket: a ticket function gives one, else the client sends its token only", async () => {
  const reconnected = async (options: { ticket?: string | (() => string); token?: string }) => {
    const client = connectShard("west", { subscriberId: "p1", baseUrl: "h", ...options });
    await settle();
    const first = sockets[sockets.length - 1];
    first.readyState = 1;
    first.onopen?.();
    first.onmessage?.({ data: jsonFrame(4, 7, { shard: "west", ticket: "" }) });
    first.close();
    await settle();
    const protocols = sockets[sockets.length - 1].protocols;
    expect(sockets[sockets.length - 1]).not.toBe(first);
    client.close();
    return protocols;
  };
  expect(await reconnected({ ticket: () => "own" })).toEqual(["ticket.own"]);
  expect(await reconnected({ token: "tok" })).toEqual(["bearer.tok"]);
});

test("a refused fixed ticket stops reconnecting with an error", async () => {
  const errors: string[] = [];
  const before = sockets.length;
  const client = connectShard("zone", { subscriberId: "p1", baseUrl: "h", ticket: "stale" });
  client.onError((e) => errors.push(e.message));
  sockets[before].closeFromServer(1008, "unauthorized: shard ticket signature does not verify");
  await settle();
  await settle();
  expect(sockets.length).toBe(before + 1);
  expect(errors).toEqual([
    "shard zone refused the connection (unauthorized: shard ticket signature does not verify); pass a ticket function to get new tickets",
  ]);
  client.close();
});

test("a refused ticket from a ticket function reconnects with a new ticket", async () => {
  let n = 0;
  const before = sockets.length;
  const client = connectShard("zone", {
    subscriberId: "p1",
    baseUrl: "h",
    ticket: () => `t${++n}`,
  });
  await settle();
  sockets[before].closeFromServer(1008, "unauthorized: shard ticket expired");
  await settle();
  await settle();
  expect(sockets.length).toBe(before + 2);
  expect(sockets[before + 1].protocols).toEqual(["ticket.t2"]);
  client.close();
});

test("a shard that is not found yet keeps retrying with a fixed ticket", async () => {
  const before = sockets.length;
  const client = connectShard("zone", { subscriberId: "p1", baseUrl: "h", ticket: "fixed" });
  sockets[before].closeFromServer(1008, 'shard "zone" not found');
  await settle();
  await settle();
  expect(sockets.length).toBe(before + 2);
  client.close();
});
