// Server-Sent Events transport. One-way GET stream of change events
// from a dedicated `/events` endpoint on baseUrl-port+2, or `sseUrl`.
//
// SSE has no uplink, so `send()` is a no-op — the engine continues to
// dispatch subscribe / presence / topic frames through this method but
// they don't reach the wire on this transport. Apps that need
// bidirectional should pick WebSocket; SSE is for read-only mirror
// clients (dashboards, monitors) that don't subscribe to anything
// individually.
//
// Reconnect: SSE has its own browser-level reconnect, but it can't see
// our auth token (no header on the GET retry), so we own the reconnect
// loop here too — close on error, jittered backoff, pull-on-reconnect.

import type { ChangeEvent } from "../types";
import { parseLiveFrame } from "./frame";
import { ReconnectBackoff } from "./reconnect";
import type { Transport, TransportHost } from "./types";

export class SseTransport implements Transport {
  private readonly host: TransportHost;
  private es: EventSource | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly backoff: ReconnectBackoff;

  constructor(host: TransportHost) {
    this.host = host;
    this.backoff = new ReconnectBackoff(host.reconnectDelayMs);
  }

  start(): void {
    if (!this.host.isRunning()) return;
    if (!this.host.isLeader()) return;
    if (this.es) return;

    const sseUrl = this.deriveSseUrl();
    try {
      const es = new EventSource(sseUrl);
      this.es = es;
      // A replaced stream's events belong to a closed connection.
      es.onopen = () => {
        if (this.es !== es) return;
        this.host.setStatus("connected");
        this.backoff.reset();
        this.host.onConnected();
      };
      es.onmessage = (event) => {
        if (this.es !== es) return;
        const frame = parseLiveFrame(event.data as string);
        switch (frame.kind) {
          case "change":
            this.host.onChangeEvent(frame.change);
            return;
          case "message":
            this.host.onJsonMessage(frame.message);
            return;
          case "malformed":
            this.host.onMalformedFrame();
            return;
        }
      };
      es.onerror = () => {
        try {
          es.close();
        } catch {
          /* may already be closed */
        }
        if (this.es === es) this.es = null;
        if (!this.host.isRunning()) return;
        this.host.setStatus("reconnecting");
        // The server ends a stream it cannot deliver to; the stream end
        // carries no reason, so every end counts.
        this.host.onDisconnected({ resyncRequired: true });
        this.scheduleReconnect();
      };
    } catch {
      // EventSource constructor threw at runtime — rare, but a buggy
      // polyfill or a malformed URL can land here. The `transport: "sse"`
      // → polling fallback for the "EventSource undefined" case lives in
      // `createTransport`; this catch covers the narrower "exists but
      // failed to construct" case. Schedule a reconnect so we retry
      // rather than silently giving up.
      this.scheduleReconnect();
    }
  }

  stop(): void {
    if (this.es) {
      try {
        this.es.close();
      } catch {
        /* may already be closed */
      }
      this.es = null;
    }
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  /** SSE is one-way. The engine still calls send() for subscribe /
   *  presence / topic / ping, but those frames have nowhere to go.
   *  Silent no-op rather than throw: a no-op keeps app code identical
   *  across transports. */
  send(_msg: unknown): void {
    /* no uplink on SSE */
  }

  /** SSE is always "open enough" to receive once the EventSource is
   *  attached and not in CLOSED. We expose this for the engine's
   *  `connected` getter so UI status matches reality. */
  isOpen(): boolean {
    return (
      this.es !== null && this.es.readyState !== EventSource.CLOSED
    );
  }

  bumpReconnect(by = 1): void {
    this.backoff.bump(by);
  }

  // ---- internals --------------------------------------------------------

  private scheduleReconnect(): void {
    if (!this.host.isRunning()) return;
    this.backoff.bump();
    const delay = this.backoff.nextDelayMs();
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      void this.host.performReconnectPull().then(() => this.start());
    }, delay);
  }

  /** `sseUrl` when the app set one, else `/events` on the base URL's host
   *  and scheme, two ports up. A base URL without a port is a host behind a
   *  proxy, which serves `/events` on the same port. */
  private deriveSseUrl(): string {
    if (this.host.sseUrl) return this.host.sseUrl;
    const url = new URL(this.host.baseUrl);
    const port = url.port ? `:${parseInt(url.port, 10) + 2}` : "";
    return `${url.protocol}//${url.hostname}${port}/events`;
  }
}
