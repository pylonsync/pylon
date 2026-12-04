# Architecture

The crate list is in `Cargo.toml` (`[workspace] members`) and the package list
is `packages/*`. This file records the boundaries and choices that the code
does not state on its own.

## Boundaries

- `crates/router` owns every URL under `/api/*` (`crates/router/src/routes/`).
  It depends on traits only, not on `tiny_http`, so the same `route()` runs on
  SQLite, Postgres, and the Workers adapter.
- `crates/http` defines the `DataStore` trait. That trait is the line between
  platform-independent logic and the self-hosted server in `crates/runtime`.
- TypeScript functions run in Bun child processes (`crates/functions`). Every
  `ctx.db` call goes back to Rust and runs inside the transaction for that
  call. A throw rolls the call back; a return commits it.

## Two kinds of real-time

- Sync (`crates/sync`, `packages/sync`) keeps client replicas current. It is
  server-authoritative and durable: an append-only change log, pulled over
  HTTP, with WebSocket/SSE hints. `crdt: true` entities merge with Loro.
- Shards (`crates/realtime`) are tick-driven simulations for games. Each shard
  owns its state and sends snapshot deltas to its subscribers.

## Deliberate choices

- No ORM. SQL comes from the manifest and is always parameterized.
- No async runtime in the HTTP path. `tiny_http` is blocking with one thread
  per connection, which is simpler to debug and fast enough for one machine.
- One binary. No broker, no service mesh, no gRPC.
- Entity HTTP writes are atomic per request, function handlers per call.
  Workflows are not atomic; they are durable steps with retries.
- `crates/workers` compiles for wasm32 but is not a supported deploy target.
