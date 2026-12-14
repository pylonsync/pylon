// WebSocket transport. Owns the active socket, the keepalive ping/pong
// watchdog, the connect-handshake watchdog, the stable-connection timer
// (5s window before backoff resets), and reconnect scheduling.
//
// Frame routing: this transport only does the bare minimum — recognize
// binary vs JSON and call back into the host (engine) for actual
// dispatch. The host has the typed envelope table (change events,
// reactive results, row revocations, session-changed, presence).
//
// Liveness: mobile browsers and silent proxies regularly leave TCP
// connections half-open without a Close frame (`ws.readyState` stays
// OPEN and `onclose` never fires). Every keepalive `{"type":"ping"}`
// arms a `pongTimeoutMs` watchdog; ANY inbound frame (pong, change
// event, binary frame, etc.) clears it. If the deadline expires, we
// detach handlers, close the zombie socket, and immediately run the
// disconnect/reconnect path (`performReconnectPull()` + fresh socket)
// rather than waiting minutes for the OS TCP close handshake.
//
// Token handling: browser WebSocket has no header API, so we pass the
// bearer token as a `bearer.<percent-encoded>` subprotocol per
// RFC 6455 §1.9. Native clients can still use Authorization: Bearer.

import type { ChangeEvent } from "../types";
import { parseLiveFrame } from "./frame";
import { ReconnectBackoff } from "./reconnect";
import type { Transport, TransportHost } from "./types";

const STABLE_CONNECTION_MS = 5_000;
const DEFAULT_PING_INTERVAL_MS = 25_000;
const DEFAULT_PONG_TIMEOUT_MS = 10_000;
const DEFAULT_CONNECT_TIMEOUT_MS = 15_000;

/** The server's close code for "resync required": it could not deliver a
 *  change or a control frame to this connection. */
export const RESYNC_REQUIRED_CLOSE = 4410;

export class WebSocketTransport implements Transport {
  private readonly host: TransportHost;
  private ws: WebSocket | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private stableTimer: ReturnType<typeof setTimeout> | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private pongTimer: ReturnType<typeof setTimeout> | null = null;
  private connectTimer: ReturnType<typeof setTimeout> | null = null;
  private resolvingRelay = false;
  /** Numbers relay-target lookups. `stop()` moves it on, so a lookup
   *  that answers after a stop (or a lost leadership) opens nothing. */
  private relayAttempt = 0;
  private readonly backoff: ReconnectBackoff;

  constructor(host: TransportHost) {
    this.host = host;
    this.backoff = new ReconnectBackoff(host.reconnectDelayMs);
  }

  start(): void {
    if (!this.host.isRunning()) return;
    // Followers never open a WS — the leader's fanout is mirrored over
    // the BroadcastChannel.
    if (!this.host.isLeader()) return;
    // Already connected / connecting? Don't stack a second socket.
    if (this.ws || this.resolvingRelay) return;

    // Relay mode: the connect target is minted per-attempt (signed
    // blob + since cursor). The blob travels in the `bearer.<blob>`
    // subprotocol via connectTo, NOT the URL — keeping the live
    // credential out of proxy/CDN access logs.
    if (this.host.getRelayTarget) {
      this.resolvingRelay = true;
      const attempt = ++this.relayAttempt;
      const current = () => attempt === this.relayAttempt;
      this.host
        .getRelayTarget()
        .then((target) => {
          if (!current()) return;
          this.resolvingRelay = false;
          if (!this.host.isRunning() || !this.host.isLeader() || this.ws) return;
          if (!target) {
            this.scheduleReconnect();
            return;
          }
          if (target === "origin") {
            this.connectTo(this.host.wsUrl ?? this.deriveWsUrl(), this.host.getToken());
            return;
          }
          this.connectTo(target.url, target.blob);
        })
        .catch(() => {
          // getRelayTarget shouldn't reject (the engine's impl catches
          // to null), but a custom host might — never wedge on a stuck
          // resolvingRelay flag.
          if (!current()) return;
          this.resolvingRelay = false;
          this.scheduleReconnect();
        });
      return;
    }

    this.connectTo(this.host.wsUrl ?? this.deriveWsUrl(), this.host.getToken());
  }

  private connectTo(wsUrl: string, token: string | undefined): void {
    let ws: WebSocket;
    try {
      if (token) {
        const proto = `bearer.${encodeURIComponent(token)}`;
        ws = new WebSocket(wsUrl, proto);
      } else {
        ws = new WebSocket(wsUrl);
      }
    } catch {
      this.scheduleReconnect();
      return;
    }

    this.ws = ws;
    ws.binaryType = "arraybuffer";

    // Handshake watchdog: a cellular/Wi-Fi handoff can leave a socket
    // stuck in CONNECTING indefinitely without ever firing onopen or
    // onclose. Tear it down and reconnect after connectTimeoutMs.
    this.clearConnectTimer();
    const connectTimeoutMs =
      this.host.connectTimeoutMs ?? DEFAULT_CONNECT_TIMEOUT_MS;
    this.connectTimer = setTimeout(() => {
      this.connectTimer = null;
      if (this.ws === ws && ws.readyState !== WebSocket.OPEN) {
        this.handleDrop(ws);
      }
    }, connectTimeoutMs);

    ws.onopen = () => {
      if (this.ws !== ws) return;
      this.clearConnectTimer();
      this.clearPongTimer();

      // Flip to "connected" immediately so UI consumers can clear the
      // "reconnecting" indicator the moment data starts flowing again.
      // The stable-window timer below decides when to RESET the
      // backoff counter — a socket that opens then closes inside a
      // few seconds (auth failure, server 1008) would otherwise let
      // the reconnect loop fire at ~2/sec forever.
      this.host.setStatus("connected");
      if (this.stableTimer) clearTimeout(this.stableTimer);
      this.stableTimer = setTimeout(() => {
        this.backoff.reset();
        this.stableTimer = null;
      }, STABLE_CONNECTION_MS);

      // Client-side keepalive ping + pong watchdog. Default 25s — pure
      // liveness, since the dedicated :port+1 server and upgraded
      // /api/sync/ws both use dual-thread delivery that wakes the
      // writer instantly on every broadcast.
      const pingIntervalMs = this.host.pingIntervalMs ?? DEFAULT_PING_INTERVAL_MS;
      if (this.pingTimer) clearInterval(this.pingTimer);
      this.pingTimer = setInterval(() => {
        this.sendPing(ws);
      }, pingIntervalMs);

      this.host.onConnected();
    };

    ws.onmessage = (event) => {
      if (this.ws !== ws) return;
      // Any inbound frame proves the connection is alive and clears an
      // outstanding pong watchdog deadline.
      this.clearPongTimer();

      // Binary frame: hand off to the host. Pylon ships every CRDT-mode
      // write as a binary [type|entity|row_id|payload] frame; @pylonsync/
      // loro is the intended decoder. The transport stays binary-agnostic
      // so future binary use cases (file streaming, video chunks…) can
      // register on the host side without churning this layer.
      if (event.data instanceof ArrayBuffer) {
        this.host.onBinaryFrame(new Uint8Array(event.data));
        return;
      }
      const frame = parseLiveFrame(event.data as string);
      switch (frame.kind) {
        case "change":
          // Through the host's apply queue, in order with pull() output.
          this.host.onChangeEvent(frame.change);
          return;
        case "message":
          // Keepalive ack: already cleared pongTimer above.
          if (frame.message.type === "pong") return;
          this.host.onJsonMessage(frame.message);
          return;
        case "malformed":
          this.host.onMalformedFrame();
          return;
      }
    };

    ws.onclose = (event) => {
      this.handleDrop(ws, (event as CloseEvent).code === RESYNC_REQUIRED_CLOSE);
    };

    ws.onerror = () => {
      // onclose (or the connect/pong watchdog) handles teardown.
    };
  }

  stop(): void {
    if (this.ws) {
      const ws = this.ws;
      this.ws = null;
      // Detach handlers so the close we're triggering doesn't kick off
      // another reconnect cycle or deliver late frames.
      ws.onopen = null;
      ws.onmessage = null;
      ws.onclose = null;
      ws.onerror = null;
      try {
        ws.close();
      } catch {
        /* socket may already be torn down */
      }
    }
    // A relay-target lookup in flight must not open a socket after stop.
    this.relayAttempt++;
    this.resolvingRelay = false;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.clearConnectionTimers();
  }

  send(msg: unknown): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(msg));
    }
  }

  isOpen(): boolean {
    return this.ws?.readyState === WebSocket.OPEN;
  }

  /** Bump the reconnect counter explicitly. Used for the 429 RESYNC
   *  case where the engine wants the next delay to be 3 steps further
   *  out — protects the server from a 429-loop where a 429 on pull
   *  triggers onclose → reconnect → pull → 429 in a tight cycle. */
  bumpReconnect(by = 1): void {
    this.backoff.bump(by);
  }

  /** Actively verify liveness (called on tab foreground / browser
   *  `online`). On an open socket, sends a ping immediately so a
   *  half-open socket is detected within `pongTimeoutMs` instead of
   *  waiting up to `pingIntervalMs`. If currently sleeping in a
   *  reconnect backoff, wakes immediately to pull + reconnect. */
  probe(): void {
    if (!this.host.isRunning() || !this.host.isLeader()) return;
    if (this.ws) {
      if (this.ws.readyState === WebSocket.OPEN) {
        this.sendPing(this.ws);
      }
      return;
    }
    if (!this.resolvingRelay && this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
      this.backoff.reset();
      void this.host.performReconnectPull().then(() => this.start());
    }
  }

  // ---- internals --------------------------------------------------------

  private sendPing(ws: WebSocket): void {
    if (this.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
    try {
      ws.send('{"type":"ping"}');
    } catch {
      this.handleDrop(ws);
      return;
    }
    // Never push out an already-armed pong deadline — if pingIntervalMs
    // is shorter than pongTimeoutMs (or probe() fires while a ping is
    // already awaiting pong), the original deadline must still fire.
    if (this.pongTimer === null) {
      const pongTimeoutMs = this.host.pongTimeoutMs ?? DEFAULT_PONG_TIMEOUT_MS;
      this.pongTimer = setTimeout(() => {
        this.pongTimer = null;
        if (this.ws === ws) {
          this.handleDrop(ws);
        }
      }, pongTimeoutMs);
    }
  }

  private handleDrop(ws: WebSocket, resyncRequired = false): void {
    if (this.ws !== ws) return;
    this.ws = null;
    // Detach handlers before calling close() so a half-open socket
    // whose TCP close completes later cannot fire a second drop.
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    ws.onerror = null;
    try {
      ws.close();
    } catch {
      /* socket may already be torn down */
    }
    // Socket closed before the stable-window timer fired — treat
    // this as an unstable connection and DON'T reset the backoff.
    // The growing delay protects the server from a tight loop.
    this.clearConnectionTimers();
    if (this.host.isRunning()) {
      this.host.setStatus("reconnecting");
    }
    this.host.onDisconnected({ resyncRequired });
    this.scheduleReconnect();
  }

  private clearConnectionTimers(): void {
    if (this.stableTimer) {
      clearTimeout(this.stableTimer);
      this.stableTimer = null;
    }
    if (this.pingTimer) {
      clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
    this.clearPongTimer();
    this.clearConnectTimer();
  }

  private clearPongTimer(): void {
    if (this.pongTimer) {
      clearTimeout(this.pongTimer);
      this.pongTimer = null;
    }
  }

  private clearConnectTimer(): void {
    if (this.connectTimer) {
      clearTimeout(this.connectTimer);
      this.connectTimer = null;
    }
  }

  private scheduleReconnect(): void {
    if (!this.host.isRunning()) return;
    this.backoff.bump();
    const delay = this.backoff.nextDelayMs();
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      // Pull any missed changes before the next connect attempt, then
      // reconnect. The pull is engine-side so retries / 410 handling
      // / session resets stay centralized.
      void this.host.performReconnectPull().then(() => this.start());
    }, delay);
  }

  private deriveWsUrl(): string {
    const url = new URL(this.host.baseUrl);
    const scheme = url.protocol === "https:" ? "wss" : "ws";
    // Always multiplex WS on the same origin via `/api/sync/ws`. The
    // Pylon runtime accepts the Upgrade on its main HTTP port, so any
    // reverse proxy that already forwards `/api/*` carries the
    // WebSocket through too (Vite's `ws: true` proxy, Next.js
    // rewrites, CDNs with WS support). The legacy port+1 fallback is
    // still available on the runtime; we just don't derive it client-
    // side anymore because any setup where the page origin wasn't
    // equal to the API origin would compute ws://localhost:3001 — which
    // doesn't exist and bypasses the dev-server proxy.
    return `${scheme}://${url.host}/api/sync/ws`;
  }
}
