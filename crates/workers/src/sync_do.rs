//! `PylonSync` — the Durable Object sync relay
//! (https://docs.pylonsync.com/operations/sync-relay).
//!
//! The machine owns the change log and `seq`; this DO owns DELIVERY:
//! hibernating client WebSockets, a bounded recent-event ring in DO
//! storage, and per-subscriber policy filtering via
//! [`crate::relay_core::RelayFilter`]. It holds no truth — a lost
//! event degrades to a catch-up read against the machine.
//!
//! One DO instance per app (`id_from_name(app)`), routed by the worker
//! fetch handler under `/sync/*?app=...`:
//!
//! - `POST /sync/manifest` (machine, HMAC) — `{"manifest":…,
//!   "auth_user":…}`. Stored; the `PolicyEngine` compiles from it.
//!   Until it arrives the DO fails CLOSED: sockets are accepted but no
//!   frame is delivered, and pushes are refused with 409.
//!   A push names the manifest it was written under
//!   (`manifest_digest`); a push for another manifest is refused with
//!   409 too. A changed manifest empties the replay ring.
//! - `POST /sync/disable` (machine, HMAC) — `{"app":…, "reasons":[…]}`.
//!   The app's server does not use the relay (its read rules need what
//!   the relay cannot run). Drops the manifest, closes client sockets
//!   with 4409, and refuses new ones until a manifest is accepted again.
//!   Machine-to-machine cluster sockets stay open.
//! - `POST /sync/run` (machine, HMAC) — `{"app":…, "log_epoch":…}` →
//!   `{"run":n}`. A server with an in-memory change log takes a run
//!   number before its first push; numbers increase with each request.
//!   A push carries it, and a push from a lower run than the highest one
//!   accepted is refused with 410: a stopped server's last batch cannot
//!   replace the server that started after it.
//! - `POST /sync/end` (machine, HMAC) — `{"app":…, "users":[…],
//!   "at_ms":…}`. The access of these users changed: a sign-out, a revoked
//!   session or key, a changed role. Closes their client sockets with 4401
//!   and refuses auth blobs issued at or before `at_ms`.
//! - `POST /sync/redact` (machine, HMAC) — `{"app":…}`. A user was
//!   purged: drops the row data of every stored event. Clients that are
//!   behind get 4410 and pull from the server.
//! - `POST /sync/push` (machine, HMAC) — `{"events":[ChangeEvent…]}`
//!   with RAW `data`/`prev_data`. Delivered in number order, filtered per
//!   subscriber, then kept in the ring ([`DeliveryOrder`]). An event above
//!   the next number waits up to one second for it; after that every
//!   client socket closes with 4410 and the clients pull from the server.
//!   The first batch after a start or a manifest change starts the order
//!   and closes the client sockets opened before it.
//! - `GET /sync/ws?app=…[&since=<seq>]` (client) — WebSocket upgrade.
//!   The signed auth blob (`pylon_auth::relay_blob`) rides the
//!   `bearer.<blob>` subprotocol, NOT the URL (keeps the credential out
//!   of proxy logs). The blob is app-bound: the DO rejects one minted
//!   for a different app. `since` replays the ring tail after that seq
//!   before live frames; a cursor older than the ring closes with 4410
//!   so the client falls back to `/api/sync/pull`.
//! - `POST /sync/cluster/push` + `GET /sync/cluster/ws` (machines,
//!   HMAC) — raw origin-to-origin cluster envelopes. This is the managed
//!   Pylon Cloud transport for changes, presence, sessions, and CRDT frames.
//!
//! Auth blobs expire (default 15 min): the fan-out path closes expired
//! sockets with 4401 so clients re-handshake against the machine. That
//! bounds the access of a user whose `/sync/end` did not arrive.
//!
//! Everything here is async with ZERO `block_on` — `block_on` on
//! wasm32 can't yield to the JS event loop and hangs at runtime even
//! though `cargo check` passes (see crates/workers/README.md).

#![cfg(feature = "workers")]

use std::cell::RefCell;
use std::collections::HashMap;

use worker::{
    durable_object, Date, DurableObject, Env, Method, Request, Response, Result, State,
    WebSocketPair,
};

use crate::relay_core::{
    cluster_event_key, ended_key, event_key, parse_cluster_event_key, parse_event_key,
    parse_pending_key, pending_key, run_is_replaced, Admitted, ClusterRing, DeliveryOrder,
    EndedAccess, EventRing, RelayFilter, CLUSTER_RING_CAPACITY, ENDED_KEY_PREFIX, RING_CAPACITY,
};
use pylon_auth::relay_blob::{AccessEnd, RelayAuthClaims};
use pylon_cluster::{Envelope, RelayFrame};
use pylon_sync::ChangeEvent;

/// Socket close codes (application range 4000-4999).
const CLOSE_TOKEN_EXPIRED: u16 = 4401;
const CLOSE_RESYNC_REQUIRED: u16 = 4410;
const CLOSE_CLUSTER_RESYNC_REQUIRED: u16 = 4411;
/// Reason sent with [`CLOSE_TOKEN_EXPIRED`] when `POST /sync/end` ended the
/// access behind a socket.
const ACCESS_CHANGED: &str = "the access of this user changed";
/// The server does not use the relay for this app: sync over its socket.
const CLOSE_RELAY_DISABLED: u16 = 4409;

const MANIFEST_KEY: &str = "mf";
/// Present while the app's server has disabled the relay.
const DISABLED_KEY: &str = "off";
/// [`EventRing::floor`]: the newest seq a manifest change dropped.
const RING_FLOOR_KEY: &str = "ring_floor";
/// [`DeliveryOrder::through`]. Absent: events go out as they arrive.
const THROUGH_KEY: &str = "through";
/// [`DeliveryOrder::expected`].
const EXPECTED_KEY: &str = "expected";
/// [`DeliveryOrder::deadline`], in milliseconds since the epoch.
const DEADLINE_KEY: &str = "deadline";
/// The `log_epoch` of the last push: the server's change log restarted its
/// numbers when it changes. Absent for a durable log.
const LOG_EPOCH_KEY: &str = "log_epoch";
/// The epochs a newer one replaced, newest last, as a JSON array. A push
/// from one of them (a stopped server's last batches) is refused with 410.
const RETIRED_EPOCHS_KEY: &str = "retired_epochs";
/// The next number `POST /sync/run` hands out.
const RUN_NEXT_KEY: &str = "run_next";
/// The highest run number of an accepted push.
const RUN_KEY: &str = "run";
/// How many replaced epochs the DO keeps.
const RETIRED_EPOCHS_MAX: usize = 32;

#[durable_object]
pub struct PylonSync {
    state: State,
    env: Env,
    /// Compiled policy filter. `None` until the machine's manifest
    /// push arrives (fail closed) or after a hibernation wake before
    /// [`Self::hydrate`] restores it from storage.
    filter: RefCell<Option<RelayFilter>>,
    ring: RefCell<EventRing>,
    /// Live delivery order. Its held events are stored under `p:{seq}`.
    order: RefCell<DeliveryOrder>,
    /// See [`LOG_EPOCH_KEY`].
    log_epoch: RefCell<Option<String>>,
    /// See [`RETIRED_EPOCHS_KEY`].
    retired_epochs: RefCell<Vec<String>>,
    /// See [`RUN_NEXT_KEY`].
    run_next: RefCell<u64>,
    /// See [`RUN_KEY`].
    run: RefCell<Option<u64>>,
    cluster_ring: RefCell<ClusterRing>,
    /// Per-connection verified claims, keyed by the connection id
    /// carried in the socket's hibernation tag (`c:<id>`). Mirrored in
    /// storage under `conn:<id>` so a wake can re-resolve a socket.
    conns: RefCell<HashMap<String, RelayAuthClaims>>,
    conn_counter: RefCell<u32>,
    /// When each user's access last changed (`POST /sync/end`), stored
    /// under `end:{user}`.
    ended: RefCell<EndedAccess>,
    hydrated: RefCell<bool>,
    /// The app's server has disabled the relay (`POST /sync/disable`).
    disabled: RefCell<bool>,
    /// [`pylon_auth::relay_blob::manifest_digest`] of the manifest
    /// `filter` was built from.
    manifest_digest: RefCell<Option<String>>,
}

#[durable_object]
impl DurableObject for PylonSync {
    fn new(state: State, env: Env) -> Self {
        Self {
            state,
            env,
            filter: RefCell::new(None),
            ring: RefCell::new(EventRing::default()),
            order: RefCell::new(DeliveryOrder::default()),
            log_epoch: RefCell::new(None),
            retired_epochs: RefCell::new(Vec::new()),
            run_next: RefCell::new(1),
            run: RefCell::new(None),
            cluster_ring: RefCell::new(ClusterRing::default()),
            conns: RefCell::new(HashMap::new()),
            conn_counter: RefCell::new(0),
            ended: RefCell::new(EndedAccess::default()),
            hydrated: RefCell::new(false),
            disabled: RefCell::new(false),
            manifest_digest: RefCell::new(None),
        }
    }

    async fn fetch(&mut self, req: Request) -> Result<Response> {
        let mut req = req;
        self.hydrate().await?;
        let path = req.path();
        let method = req.method();
        match (method, path.as_str()) {
            (Method::Post, "/sync/manifest") => self.handle_manifest(&mut req).await,
            (Method::Post, "/sync/disable") => self.handle_disable(&mut req).await,
            (Method::Post, "/sync/end") => self.handle_end(&mut req).await,
            (Method::Post, "/sync/run") => self.handle_run(&mut req).await,
            (Method::Post, "/sync/redact") => self.handle_redact(&mut req).await,
            (Method::Post, "/sync/push") => self.handle_push(&mut req).await,
            (Method::Post, "/sync/cluster/push") => self.handle_cluster_push(&mut req).await,
            (Method::Get, "/sync/cluster/ws") => self.handle_cluster_ws(&req).await,
            (Method::Get, "/sync/ws") => self.handle_ws(&req).await,
            (Method::Get, "/sync/status") => self.handle_status(&mut req).await,
            _ => Response::error("not found", 404),
        }
    }

    /// A missing number's grace ended, or held events wait after a
    /// restart: release what follows `through`, or end the connections.
    async fn alarm(&mut self) -> Result<Response> {
        self.hydrate().await?;
        self.release_held().await?;
        Response::ok("")
    }

    async fn websocket_message(
        &mut self,
        ws: worker::WebSocket,
        msg: worker::WebSocketIncomingMessage,
    ) -> Result<()> {
        self.hydrate().await?;
        let text = match msg {
            worker::WebSocketIncomingMessage::String(s) => s,
            worker::WebSocketIncomingMessage::Binary(_) => return Ok(()),
        };
        let parsed: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => return Ok(()),
        };
        match parsed.get("type").and_then(|t| t.as_str()) {
            Some("ping") => {
                let _ = ws.send_with_str(r#"{"type":"pong"}"#);
            }
            // In-band catch-up without reconnecting: replay the ring
            // tail after `since`, filtered for this subscriber.
            Some("pull") => {
                let since = parsed.get("since").and_then(|s| s.as_u64()).unwrap_or(0);
                if let Some(claims) = self.claims_for(&ws).await {
                    if claims.exp <= now_secs() {
                        let _ = ws.close(Some(CLOSE_TOKEN_EXPIRED), Some("relay token expired"));
                        return Ok(());
                    }
                    if self.ended.borrow().refuses(&claims) {
                        let _ = ws.close(Some(CLOSE_TOKEN_EXPIRED), Some(ACCESS_CHANGED));
                        return Ok(());
                    }
                    self.replay_since(&ws, &claims, since);
                }
            }
            // Everything else (room/crdt/reactive subscriptions) is a
            // machine-WS feature the relay doesn't carry. Ignored, not
            // an error — the SDK replays them blindly on connect.
            _ => {}
        }
        Ok(())
    }

    async fn websocket_close(
        &mut self,
        ws: worker::WebSocket,
        _code: usize,
        _reason: String,
        _was_clean: bool,
    ) -> Result<()> {
        if let Some(id) = conn_id_of(&self.state, &ws) {
            self.conns.borrow_mut().remove(&id);
            let _ = self.state.storage().delete(&format!("conn:{id}")).await;
        }
        Ok(())
    }
}

fn now_secs() -> u64 {
    Date::now().as_millis() / 1000
}

fn conn_id_of(state: &State, ws: &worker::WebSocket) -> Option<String> {
    state
        .get_tags(ws)
        .into_iter()
        .find_map(|t| t.strip_prefix("c:").map(str::to_string))
}

fn origin_id_of(state: &State, ws: &worker::WebSocket) -> Option<String> {
    state
        .get_tags(ws)
        .into_iter()
        .find_map(|t| t.strip_prefix("o:").map(str::to_string))
}

/// The app this request was routed to (the worker's `?app=` param).
/// Every signed payload and every auth blob is bound to an app; the DO
/// rejects a mismatch, which is what stops a cross-app replay on a
/// shared-secret worker.
fn routed_app(req: &Request) -> String {
    req.url()
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "app")
                .map(|(_, v)| v.to_string())
        })
        .unwrap_or_default()
}

impl PylonSync {
    /// Restore filter, rings, and connection claims after a hibernation
    /// wake. Storage layout: `mf` (manifest payload string),
    /// `e:{seq:020}` (event JSON), `conn:{id}` (claims JSON).
    /// Load the DO's state from storage once per wake. A failed listing is
    /// an error, and the request fails: serving it from empty state would
    /// answer an old cursor as current.
    async fn hydrate(&self) -> Result<()> {
        if *self.hydrated.borrow() {
            return Ok(());
        }
        // Flag flips only AFTER the awaited loads below complete — set
        // early and a concurrent handler could observe an empty ring /
        // conn map (skipping a live socket, or clobbering a just-pushed
        // event). The loads are idempotent, so a double-hydrate before
        // the flag flips is harmless; a premature "done" is not.
        let storage = self.state.storage();
        if let Ok(Some(_)) = storage.get::<Option<String>>(DISABLED_KEY).await {
            *self.disabled.borrow_mut() = true;
        }

        if let Ok(payload) = storage.get::<String>(MANIFEST_KEY).await {
            match RelayFilter::from_manifest_payload(&payload) {
                Ok(f) => {
                    *self.filter.borrow_mut() = Some(f);
                    *self.manifest_digest.borrow_mut() =
                        Some(pylon_auth::relay_blob::manifest_digest(&payload));
                }
                Err(e) => worker::console_log!("[pylon-sync] stored manifest unusable: {e}"),
            }
        }
        let map = storage.list().await?;
        let ring_floor: RefCell<u64> = RefCell::new(0);
        let through: RefCell<Option<u64>> = RefCell::new(None);
        let expected: RefCell<u64> = RefCell::new(0);
        let deadline: RefCell<Option<u64>> = RefCell::new(None);
        let log_epoch: RefCell<Option<String>> = RefCell::new(None);
        let retired_epochs: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let run_next: RefCell<u64> = RefCell::new(1);
        let run: RefCell<Option<u64>> = RefCell::new(None);
        let held: RefCell<Vec<ChangeEvent>> = RefCell::new(Vec::new());
        let events: RefCell<Vec<ChangeEvent>> = RefCell::new(Vec::new());
        let cluster_frames: RefCell<Vec<RelayFrame>> = RefCell::new(Vec::new());
        let conns: RefCell<Vec<(String, RelayAuthClaims)>> = RefCell::new(Vec::new());
        let ended: RefCell<Vec<(String, u64)>> = RefCell::new(Vec::new());
        map.for_each(&mut |value, key| {
            let Some(key_str) = key.as_string() else {
                return;
            };
            if key_str == RING_FLOOR_KEY {
                if let Ok(floor) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *ring_floor.borrow_mut() = floor;
                }
            } else if key_str == THROUGH_KEY {
                if let Ok(seq) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *through.borrow_mut() = Some(seq);
                }
            } else if key_str == EXPECTED_KEY {
                if let Ok(seq) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *expected.borrow_mut() = seq;
                }
            } else if key_str == DEADLINE_KEY {
                if let Ok(ms) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *deadline.borrow_mut() = Some(ms);
                }
            } else if key_str == LOG_EPOCH_KEY {
                if let Ok(epoch) = serde_wasm_bindgen::from_value::<String>(value) {
                    *log_epoch.borrow_mut() = Some(epoch);
                }
            } else if key_str == RUN_NEXT_KEY {
                if let Ok(n) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *run_next.borrow_mut() = n;
                }
            } else if key_str == RUN_KEY {
                if let Ok(n) = serde_wasm_bindgen::from_value::<u64>(value) {
                    *run.borrow_mut() = Some(n);
                }
            } else if key_str == RETIRED_EPOCHS_KEY {
                if let Ok(s) = serde_wasm_bindgen::from_value::<String>(value) {
                    if let Ok(list) = serde_json::from_str::<Vec<String>>(&s) {
                        *retired_epochs.borrow_mut() = list;
                    }
                }
            } else if parse_pending_key(&key_str).is_some() {
                if let Ok(s) = serde_wasm_bindgen::from_value::<String>(value) {
                    if let Ok(ev) = serde_json::from_str::<ChangeEvent>(&s) {
                        held.borrow_mut().push(ev);
                    }
                }
            } else if parse_event_key(&key_str).is_some() {
                if let Ok(s) = serde_wasm_bindgen::from_value::<String>(value) {
                    if let Ok(ev) = serde_json::from_str::<ChangeEvent>(&s) {
                        events.borrow_mut().push(ev);
                    }
                }
            } else if parse_cluster_event_key(&key_str).is_some() {
                if let Ok(s) = serde_wasm_bindgen::from_value::<String>(value) {
                    if let Ok(frame) = serde_json::from_str::<RelayFrame>(&s) {
                        cluster_frames.borrow_mut().push(frame);
                    }
                }
            } else if let Some(user) = key_str.strip_prefix(ENDED_KEY_PREFIX) {
                if let Ok(at) = serde_wasm_bindgen::from_value::<u64>(value) {
                    ended.borrow_mut().push((user.to_string(), at));
                }
            } else if let Some(id) = key_str.strip_prefix("conn:") {
                if let Ok(s) = serde_wasm_bindgen::from_value::<String>(value) {
                    if let Ok(claims) = serde_json::from_str::<RelayAuthClaims>(&s) {
                        conns.borrow_mut().push((id.to_string(), claims));
                    }
                }
            }
        });
        let (ring, trimmed) = EventRing::hydrate(events.into_inner(), ring_floor.into_inner());
        *self.ring.borrow_mut() = ring;
        let through = through.into_inner();
        let held = held.into_inner();
        // A held event at or below `through` was delivered before a restart
        // cut off its delete. Delete it now: a later epoch reuses its number.
        let obsolete: Vec<u64> = match through {
            Some(through) => held
                .iter()
                .map(|e| e.seq)
                .filter(|&seq| seq <= through)
                .collect(),
            None => held.iter().map(|e| e.seq).collect(),
        };
        *self.order.borrow_mut() =
            DeliveryOrder::hydrate(through, held, expected.into_inner(), deadline.into_inner());
        *self.log_epoch.borrow_mut() = log_epoch.into_inner();
        *self.retired_epochs.borrow_mut() = retired_epochs.into_inner();
        *self.run_next.borrow_mut() = run_next.into_inner();
        *self.run.borrow_mut() = run.into_inner();
        *self.ended.borrow_mut() = EndedAccess::hydrate(ended.into_inner());
        let mut storage = self.state.storage();
        for seq in obsolete {
            storage.delete(&pending_key(seq)).await?;
        }
        for seq in trimmed {
            storage.delete(&event_key(seq)).await?;
        }
        *self.cluster_ring.borrow_mut() = ClusterRing::hydrate(cluster_frames.into_inner());
        {
            let mut conn_map = self.conns.borrow_mut();
            for (id, claims) in conns.into_inner() {
                conn_map.insert(id, claims);
            }
        }
        *self.hydrated.borrow_mut() = true;
        Ok(())
    }

    fn root_secret(&self) -> Option<String> {
        self.env
            .secret("PYLON_RELAY_SECRET")
            .map(|s| s.to_string())
            .ok()
            .or_else(|| {
                self.env
                    .var("PYLON_RELAY_SECRET")
                    .map(|v| v.to_string())
                    .ok()
            })
            .filter(|s| !s.is_empty())
    }

    fn app_secrets(&self, app: &str) -> Vec<String> {
        let Some(root) = self.root_secret() else {
            return Vec::new();
        };
        let derive = self
            .env
            .var("PYLON_RELAY_DERIVE_APP_SECRETS")
            .map(|v| matches!(v.to_string().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if derive {
            // Keep the root key valid for existing self-hosted relay users.
            // Pylon Cloud customer machines receive only the derived key.
            vec![pylon_auth::relay_blob::derive_app_secret(&root, app), root]
        } else {
            vec![root]
        }
    }

    /// Verify the machine's HMAC on a signed request and return the
    /// body. 401 on any failure — same verification primitive as the
    /// machine (`pylon_auth::trusted_mint`).
    async fn verified_body(
        &self,
        req: &mut Request,
        app: &str,
    ) -> std::result::Result<String, Response> {
        let secrets = self.app_secrets(app);
        if secrets.is_empty() {
            return Err(Response::error("PYLON_RELAY_SECRET not configured", 503)
                .unwrap_or_else(|_| Response::empty().unwrap()));
        }
        let ts: u64 = req
            .headers()
            .get("X-Pylon-Relay-Timestamp")
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let sig = req
            .headers()
            .get("X-Pylon-Relay-Signature")
            .ok()
            .flatten()
            .unwrap_or_default();
        let body = req.text().await.unwrap_or_default();
        let now = now_secs();
        let signed = secrets.iter().any(|secret| {
            pylon_auth::trusted_mint::verify_signature(secret, ts, body.as_bytes(), &sig, now)
                .is_ok()
        });
        if signed && !pylon_auth::relay_blob::is_client_claims(body.as_bytes()) {
            Ok(body)
        } else {
            Err(Response::error("relay auth failed", 401)
                .unwrap_or_else(|_| Response::empty().unwrap()))
        }
    }

    fn verify_signed_payload(
        &self,
        req: &Request,
        app: &str,
        payload: &[u8],
    ) -> std::result::Result<(), Response> {
        let secrets = self.app_secrets(app);
        if secrets.is_empty() {
            return Err(Response::error("PYLON_RELAY_SECRET not configured", 503)
                .unwrap_or_else(|_| Response::empty().unwrap()));
        }
        let ts: u64 = req
            .headers()
            .get("X-Pylon-Relay-Timestamp")
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let sig = req
            .headers()
            .get("X-Pylon-Relay-Signature")
            .ok()
            .flatten()
            .unwrap_or_default();
        let now = now_secs();
        let signed = secrets.iter().any(|secret| {
            pylon_auth::trusted_mint::verify_signature(secret, ts, payload, &sig, now).is_ok()
        });
        if signed && !pylon_auth::relay_blob::is_client_claims(payload) {
            Ok(())
        } else {
            Err(Response::error("relay auth failed", 401)
                .unwrap_or_else(|_| Response::empty().unwrap()))
        }
    }

    async fn handle_manifest(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        // The signed body carries the app it was minted for. Reject a
        // manifest whose app doesn't match this DO's — otherwise a
        // captured/self-minted manifest could be replayed to another
        // app's DO to swap its policies (cross-app leak).
        #[derive(serde::Deserialize)]
        struct AppEnvelope {
            #[serde(default)]
            app: String,
        }
        let env: AppEnvelope =
            serde_json::from_str(&body).unwrap_or(AppEnvelope { app: String::new() });
        if env.app != app {
            return Response::error("manifest app mismatch", 403);
        }
        match RelayFilter::from_manifest_payload(&body) {
            Ok(filter) => {
                let digest = pylon_auth::relay_blob::manifest_digest(&body);
                let mut storage = self.state.storage();
                // The ring's events were delivered under the read rules of
                // the manifest they were sent with. Replaying them under
                // other rules is not allowed: drop them and raise the
                // floor, so a client with an older cursor is sent to the
                // server's pull.
                // The connections got events under the old rules; held events
                // were sent under them. End both.
                let changed = self.manifest_digest.borrow().as_deref() != Some(digest.as_str());
                if changed {
                    let (seqs, floor) = {
                        let mut ring = self.ring.borrow_mut();
                        let seqs = ring.clear();
                        (seqs, ring.floor())
                    };
                    storage.put(RING_FLOOR_KEY, floor).await?;
                    for seq in seqs {
                        storage.delete(&event_key(seq)).await?;
                    }
                    self.stop_order().await?;
                    self.end_client_sockets("the app's read rules changed");
                }
                storage.put(MANIFEST_KEY, body).await?;
                storage.delete(DISABLED_KEY).await?;
                *self.disabled.borrow_mut() = false;
                *self.filter.borrow_mut() = Some(filter);
                *self.manifest_digest.borrow_mut() = Some(digest);
                Response::from_json(&serde_json::json!({ "ok": true }))
            }
            // An older manifest's read rules are not the sender's: deliver
            // nothing until a manifest is accepted.
            Err(e) => {
                *self.filter.borrow_mut() = None;
                *self.manifest_digest.borrow_mut() = None;
                self.state.storage().delete(MANIFEST_KEY).await?;
                Response::error(format!("bad manifest payload: {e}"), 400)
            }
        }
    }

    /// Hand out the next run number. The current run changes only when a
    /// push from a higher run arrives, so a number taken by a server that
    /// never pushes blocks no one.
    async fn handle_run(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        #[derive(serde::Deserialize)]
        struct Claim {
            #[serde(default)]
            app: String,
        }
        let claim: Claim = match serde_json::from_str(&body) {
            Ok(c) => c,
            Err(e) => return Response::error(format!("bad run payload: {e}"), 400),
        };
        if claim.app != app {
            return Response::error("run app mismatch", 403);
        }
        let run = {
            let mut next = self.run_next.borrow_mut();
            let run = (*next).max(1);
            *next = run + 1;
            run
        };
        self.state.storage().put(RUN_NEXT_KEY, run + 1).await?;
        Response::from_json(&serde_json::json!({ "run": run }))
    }

    /// End the access of the named users: close their client sockets and
    /// refuse the auth blobs issued up to now. A client that may still
    /// connect gets a new blob from the server.
    async fn handle_end(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        let end: AccessEnd = match serde_json::from_str(&body) {
            Ok(e) => e,
            Err(e) => return Response::error(format!("bad end payload: {e}"), 400),
        };
        if end.app != app {
            return Response::error("end app mismatch", 403);
        }
        let now_ms = Date::now().as_millis();
        // In memory before the first await, so a handshake that runs during
        // the storage writes is refused.
        let moved = self
            .ended
            .borrow_mut()
            .record(&end.users, end.at_ms, now_ms);
        let mut closed = 0usize;
        for ws in self.state.get_websockets() {
            let Some(id) = conn_id_of(&self.state, &ws) else {
                continue;
            };
            let refused = self
                .conns
                .borrow()
                .get(&id)
                .is_some_and(|claims| self.ended.borrow().refuses(claims));
            if refused {
                let _ = ws.close(Some(CLOSE_TOKEN_EXPIRED), Some(ACCESS_CHANGED));
                self.conns.borrow_mut().remove(&id);
                closed += 1;
            }
        }
        let pruned = self.ended.borrow_mut().prune(now_ms);
        let mut storage = self.state.storage();
        for (user, at_ms) in moved {
            storage.put(&ended_key(&user), at_ms).await?;
        }
        for user in pruned {
            storage.delete(&ended_key(&user)).await?;
        }
        Response::from_json(&serde_json::json!({ "ok": true, "closed": closed }))
    }

    /// Drop the row data this relay stores. The server's log is the only
    /// place that knows which events hold a purged user's data, and it still
    /// has every other event, so the relay keeps none.
    async fn handle_redact(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        #[derive(serde::Deserialize)]
        struct Redact {
            #[serde(default)]
            app: String,
        }
        let redact: Redact = match serde_json::from_str(&body) {
            Ok(r) => r,
            Err(e) => return Response::error(format!("bad redact payload: {e}"), 400),
        };
        if redact.app != app {
            return Response::error("redact app mismatch", 403);
        }
        let delivered = self.order.borrow().through();
        let held = self.order.borrow_mut().drop_held();
        let through = self.order.borrow().through();
        if through != delivered {
            self.end_client_sockets("a change did not reach the relay");
        }
        let dropped = match through {
            Some(through) => self.ring.borrow_mut().reset(through),
            None => self.ring.borrow_mut().clear(),
        };
        let floor = self.ring.borrow().floor();
        let frames = self.cluster_ring.borrow_mut().drop_row_data();
        let mut storage = self.state.storage();
        // The positions first: after a restart in between, a stored event at
        // or below them is not delivered again.
        if let Some(through) = through {
            storage.put(THROUGH_KEY, through).await?;
        }
        storage.put(RING_FLOOR_KEY, floor).await?;
        storage.delete(DEADLINE_KEY).await?;
        storage.delete_alarm().await?;
        for seq in &held {
            storage.delete(&pending_key(*seq)).await?;
        }
        for seq in &dropped {
            storage.delete(&event_key(*seq)).await?;
        }
        for frame in &frames {
            let json = serde_json::to_string(frame)?;
            storage
                .put(&cluster_event_key(frame.relay_seq), json)
                .await?;
        }
        Response::from_json(&serde_json::json!({
            "ok": true,
            "dropped": held.len() + dropped.len() + frames.len(),
        }))
    }

    async fn handle_disable(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        #[derive(serde::Deserialize)]
        struct Disable {
            #[serde(default)]
            app: String,
            #[serde(default)]
            reasons: Vec<String>,
        }
        let disable: Disable = match serde_json::from_str(&body) {
            Ok(d) => d,
            Err(e) => return Response::error(format!("bad disable payload: {e}"), 400),
        };
        if disable.app != app {
            return Response::error("disable app mismatch", 403);
        }
        // Stored before the sockets close, so a socket that reconnects is
        // refused even after a hibernation wake.
        let mut storage = self.state.storage();
        storage
            .put(DISABLED_KEY, disable.reasons.join("; "))
            .await?;
        storage.delete(MANIFEST_KEY).await?;
        self.stop_order().await?;
        *self.disabled.borrow_mut() = true;
        *self.filter.borrow_mut() = None;
        *self.manifest_digest.borrow_mut() = None;
        let mut closed = 0usize;
        for ws in self.state.get_websockets() {
            // Client sockets only; cluster sockets carry machine traffic.
            if conn_id_of(&self.state, &ws).is_some() {
                let _ = ws.close(
                    Some(CLOSE_RELAY_DISABLED),
                    Some("the server does not use the relay for this app"),
                );
                closed += 1;
            }
        }
        Response::from_json(&serde_json::json!({ "ok": true, "closed": closed }))
    }

    async fn handle_push(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(b) => b,
            Err(resp) => return Ok(resp),
        };
        #[derive(serde::Deserialize)]
        struct Push {
            #[serde(default)]
            app: String,
            /// The manifest the sender wrote these events under. Servers
            /// on releases before it was added send none.
            #[serde(default)]
            manifest_digest: Option<String>,
            /// The sender's change-log epoch; `None` for a durable log.
            #[serde(default)]
            log_epoch: Option<String>,
            /// The sender's number from `POST /sync/run`; `None` from a
            /// server that does not take one.
            #[serde(default)]
            run: Option<u64>,
            /// Every number up to this one exists; the sender dropped some
            /// of them. 0: none dropped.
            #[serde(default)]
            head: u64,
            events: Vec<ChangeEvent>,
        }
        let push: Push = match serde_json::from_str(&body) {
            Ok(p) => p,
            Err(e) => return Response::error(format!("bad push payload: {e}"), 400),
        };
        if push.app != app {
            return Response::error("push app mismatch", 403);
        }
        // A run that a newer one replaced: a stopped server's last batches.
        // Refused before the manifest checks, so its server does not send
        // its manifest again. Only replacements the DO saw count: epoch
        // strings carry a boot time, but a clock moved back at boot would
        // make a new run look older and refuse it for good.
        if let Some(epoch) = push.log_epoch.as_deref() {
            let replaced = run_is_replaced(push.run, *self.run.borrow());
            if replaced || self.retired_epochs.borrow().iter().any(|e| e == epoch) {
                return Response::error("a newer change-log epoch replaced this one", 410);
            }
        }
        // No read rules to filter with (disabled, or the manifest has not
        // arrived): refuse the batch, and the server sends its manifest
        // and the batch again.
        if self.filter.borrow().is_none() {
            return Response::error("the relay holds no manifest for this app", 409);
        }
        // Written under another manifest (a replica on another release):
        // its read rules are not the ones this DO would filter with.
        if let Some(sent) = push.manifest_digest.as_deref() {
            if self.manifest_digest.borrow().as_deref() != Some(sent) {
                return Response::error("the relay holds another manifest for this app", 409);
            }
        }

        let mut storage = self.state.storage();
        // The server's log restarted its numbers: the order, the ring and
        // the connections are all for the old numbers.
        if push.log_epoch != *self.log_epoch.borrow() {
            self.change_log_epoch(push.log_epoch.clone()).await?;
        }
        if let (Some(_), Some(run)) = (push.log_epoch.as_ref(), push.run) {
            self.accept_run(run).await?;
        }

        let events: Vec<ChangeEvent> = push.events.into_iter().filter(|e| e.seq > 0).collect();
        // The first batch starts ordered delivery. The connections opened
        // before it were told the order is not kept: end them.
        if !self.order.borrow().is_ordered() {
            let first = events.iter().map(|e| e.seq).min();
            let first = first.or((push.head > 0).then(|| push.head + 1));
            if let Some(first) = first {
                self.start_order(first).await?;
            }
        }
        if !self.order.borrow().is_ordered() {
            return Response::from_json(&serde_json::json!({ "accepted": 0, "delivered": 0 }));
        }
        let mut accepted = 0usize;
        for ev in events {
            let seq = ev.seq;
            let json = serde_json::to_string(&ev).ok();
            if self.order.borrow_mut().admit(ev) != Admitted::Held {
                continue;
            }
            accepted += 1;
            // Stored before it is delivered: a restart delivers it again
            // (clients ignore a number they have), never not at all.
            if let Some(json) = json {
                storage.put(&pending_key(seq), json).await?;
            }
        }
        let raised = self.order.borrow_mut().expect(push.head);
        if raised {
            storage.put(EXPECTED_KEY, push.head).await?;
        }
        if accepted > 0 || raised {
            // Fires if this request ends before `release_held` sets it.
            storage
                .set_alarm(crate::relay_core::GAP_GRACE_MS as i64)
                .await?;
        }
        // A disable or another manifest that landed during the storage
        // writes above dropped the held events: deliver nothing.
        if let Some(sent) = push.manifest_digest.as_deref() {
            if self.manifest_digest.borrow().as_deref() != Some(sent) {
                return Response::from_json(&serde_json::json!({
                    "accepted": accepted, "delivered": 0
                }));
            }
        }
        let delivered = self.release_held().await?;
        Response::from_json(&serde_json::json!({
            "accepted": accepted, "delivered": delivered
        }))
    }

    /// Start ordered delivery below `first`: end every client connection,
    /// and empty the ring, whose events may have gaps.
    async fn start_order(&self, first: u64) -> Result<()> {
        self.order.borrow_mut().start(first);
        let Some(through) = self.order.borrow().through() else {
            return Ok(());
        };
        self.end_client_sockets("the relay starts ordered delivery");
        let dropped = self.ring.borrow_mut().reset(through);
        let mut storage = self.state.storage();
        storage.put(THROUGH_KEY, through).await?;
        storage.put(RING_FLOOR_KEY, through).await?;
        for seq in dropped {
            storage.delete(&event_key(seq)).await?;
        }
        Ok(())
    }

    /// The server's change log restarted its numbers under `epoch`: retire
    /// the old epoch, drop the order and the ring, and end the client
    /// connections.
    /// Record `run` as the current run if it is the highest one accepted.
    /// The counter moves past it too, so a later `POST /sync/run` hands
    /// out a higher number even if the counter was lost.
    async fn accept_run(&self, run: u64) -> Result<()> {
        if self.run.borrow().is_some_and(|current| current >= run) {
            return Ok(());
        }
        *self.run.borrow_mut() = Some(run);
        let mut storage = self.state.storage();
        storage.put(RUN_KEY, run).await?;
        let next = {
            let mut next = self.run_next.borrow_mut();
            *next = (*next).max(run + 1);
            *next
        };
        storage.put(RUN_NEXT_KEY, next).await?;
        Ok(())
    }

    async fn change_log_epoch(&self, epoch: Option<String>) -> Result<()> {
        let mut storage = self.state.storage();
        let old = self.log_epoch.borrow_mut().take();
        if let Some(old) = old {
            let list = {
                let mut retired = self.retired_epochs.borrow_mut();
                retired.retain(|e| Some(e) != epoch.as_ref());
                retired.push(old);
                let excess = retired.len().saturating_sub(RETIRED_EPOCHS_MAX);
                retired.drain(..excess);
                serde_json::to_string(&*retired).unwrap_or_default()
            };
            storage.put(RETIRED_EPOCHS_KEY, list).await?;
        }
        self.stop_order().await?;
        self.end_client_sockets("the server's change log restarted its numbers");
        let cleared = self.ring.borrow_mut().reset(0);
        storage.put(RING_FLOOR_KEY, 0u64).await?;
        for seq in cleared {
            storage.delete(&event_key(seq)).await?;
        }
        if let Some(epoch) = epoch.as_deref() {
            storage.put(LOG_EPOCH_KEY, epoch).await?;
        } else {
            storage.delete(LOG_EPOCH_KEY).await?;
        }
        *self.log_epoch.borrow_mut() = epoch;
        Ok(())
    }

    /// Drop the delivery order and its held events.
    async fn stop_order(&self) -> Result<()> {
        let dropped = self.order.borrow_mut().stop();
        let mut storage = self.state.storage();
        storage.delete(THROUGH_KEY).await?;
        storage.delete(EXPECTED_KEY).await?;
        storage.delete(DEADLINE_KEY).await?;
        for seq in dropped {
            storage.delete(&pending_key(seq)).await?;
        }
        storage.delete_alarm().await?;
        Ok(())
    }

    /// Deliver the held events that follow `through`, in number order. A
    /// missing number past its grace ends every client connection after
    /// them. Returns the frames sent.
    async fn release_held(&self) -> Result<usize> {
        let now_ms = Date::now().as_millis();
        let released = self.order.borrow_mut().release(now_ms);
        // Delivered before `through` is stored: a restart in between
        // sends them again, which clients ignore.
        let delivered = self.fan_out(&released.events);
        let mut storage = self.state.storage();
        let mut evicted = Vec::new();
        for ev in &released.events {
            let pushed = self.ring.borrow_mut().push(ev.clone());
            if let Some(out) = pushed {
                evicted.extend(out);
                if let Ok(json) = serde_json::to_string(ev) {
                    storage.put(&event_key(ev.seq), json).await?;
                }
            }
        }
        for seq in evicted {
            storage.delete(&event_key(seq)).await?;
        }
        let through = self.order.borrow().through();
        if released.dropped.is_some() {
            self.end_client_sockets("a change did not reach the relay");
            let through = through.unwrap_or_default();
            let cleared = self.ring.borrow_mut().reset(through);
            storage.put(RING_FLOOR_KEY, through).await?;
            for seq in cleared {
                storage.delete(&event_key(seq)).await?;
            }
        }
        // `through` and the deadline are stored before the held events
        // are deleted. A restart in between restores `through`, and
        // `hydrate` discards the held events at or below it.
        if let Some(through) = through {
            storage.put(THROUGH_KEY, through).await?;
        }
        let deadline = self.order.borrow().deadline();
        if let Some(deadline) = deadline {
            storage.put(DEADLINE_KEY, deadline).await?;
        } else {
            storage.delete(DEADLINE_KEY).await?;
        }
        let done = released.events.iter().map(|e| e.seq);
        for seq in done.chain(released.dropped.into_iter().flatten()) {
            storage.delete(&pending_key(seq)).await?;
        }
        match deadline {
            Some(deadline) => {
                let wait = deadline.saturating_sub(now_ms).max(1);
                storage.set_alarm(wait as i64).await?;
            }
            None => storage.delete_alarm().await?,
        }
        Ok(delivered)
    }

    /// Send `events` to every client connection, filtered for it. Closes
    /// an expired connection with 4401 and a connection a send failed on
    /// with 4410: it would miss this event and get later ones.
    fn fan_out(&self, events: &[ChangeEvent]) -> usize {
        if events.is_empty() {
            return 0;
        }
        let filter = self.filter.borrow();
        let Some(filter) = filter.as_ref() else {
            return 0;
        };
        let now = now_secs();
        let mut delivered = 0usize;
        for ws in self.state.get_websockets() {
            let Some(id) = conn_id_of(&self.state, &ws) else {
                continue;
            };
            let claims = self.conns.borrow().get(&id).cloned();
            let Some(claims) = claims else { continue };
            if claims.exp <= now {
                let _ = ws.close(Some(CLOSE_TOKEN_EXPIRED), Some("relay token expired"));
                continue;
            }
            let auth = claims.into_auth_context();
            for ev in events {
                let Some(frame) = filter.wire_json_for(&auth, ev) else {
                    continue;
                };
                if ws.send_with_str(&frame).is_err() {
                    let _ = ws.close(Some(CLOSE_RESYNC_REQUIRED), Some("resync required"));
                    break;
                }
                delivered += 1;
            }
        }
        delivered
    }

    /// End every client connection with 4410; machine cluster sockets stay.
    fn end_client_sockets(&self, reason: &str) {
        for ws in self.state.get_websockets() {
            if conn_id_of(&self.state, &ws).is_some() {
                let _ = ws.close(Some(CLOSE_RESYNC_REQUIRED), Some(reason));
            }
        }
    }

    async fn handle_cluster_push(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        let body = match self.verified_body(req, &app).await {
            Ok(body) => body,
            Err(resp) => return Ok(resp),
        };
        #[derive(serde::Deserialize)]
        struct Push {
            #[serde(default)]
            app: String,
            #[serde(default)]
            message_id: String,
            envelope: Envelope,
        }
        let push: Push = match serde_json::from_str(&body) {
            Ok(push) => push,
            Err(e) => return Response::error(format!("bad cluster push payload: {e}"), 400),
        };
        if push.app != app {
            return Response::error("cluster push app mismatch", 403);
        }

        if push.message_id.is_empty() || push.message_id.len() > 128 {
            return Response::error("missing or invalid cluster message_id", 400);
        }
        let (frame, inserted, evicted) = self
            .cluster_ring
            .borrow_mut()
            .push(push.envelope, push.message_id);
        if !inserted {
            return Response::from_json(&serde_json::json!({
                "accepted": 0,
                "duplicate": true,
                "relay_seq": frame.relay_seq,
            }));
        }
        if let Ok(json) = serde_json::to_string(&frame) {
            let _ = self
                .state
                .storage()
                .put(&cluster_event_key(frame.relay_seq), json.clone())
                .await;
            let mut delivered = 0usize;
            for ws in self.state.get_websockets() {
                let Some(origin_id) = origin_id_of(&self.state, &ws) else {
                    continue;
                };
                if origin_id == frame.envelope.instance_id {
                    continue;
                }
                if ws.send_with_str(&json).is_ok() {
                    delivered += 1;
                }
            }
            for seq in evicted {
                let _ = self.state.storage().delete(&cluster_event_key(seq)).await;
            }
            return Response::from_json(&serde_json::json!({
                "accepted": 1,
                "relay_seq": frame.relay_seq,
                "delivered": delivered,
            }));
        }
        Response::error("cluster frame serialization failed", 500)
    }

    async fn handle_cluster_ws(&self, req: &Request) -> Result<Response> {
        let app = routed_app(req);
        let url = req.url()?;
        let instance_id = url
            .query_pairs()
            .find(|(key, _)| key == "instance")
            .map(|(_, value)| value.to_string())
            .unwrap_or_default();
        if instance_id.is_empty() || instance_id.len() > 128 {
            return Response::error("missing or invalid instance", 400);
        }
        let signed_payload = format!("{app}.{instance_id}");
        if let Err(resp) = self.verify_signed_payload(req, &app, signed_payload.as_bytes()) {
            return Ok(resp);
        }
        let since = url
            .query_pairs()
            .find(|(key, _)| key == "since")
            .and_then(|(_, value)| value.parse::<u64>().ok());

        let pair = WebSocketPair::new()?;
        self.state
            .accept_websocket_with_tags(&pair.server, &[&format!("o:{instance_id}")]);
        if let Some(since) = since {
            self.replay_cluster_since(&pair.server, since);
        }
        Response::from_websocket(pair.client)
    }

    fn replay_cluster_since(&self, ws: &worker::WebSocket, since: u64) {
        let ring = self.cluster_ring.borrow();
        match ring.since(since) {
            Some(frames) => {
                for frame in frames {
                    if let Ok(json) = serde_json::to_string(frame) {
                        let _ = ws.send_with_str(&json);
                    }
                }
            }
            None => {
                let _ = ws.close(
                    Some(CLOSE_CLUSTER_RESYNC_REQUIRED),
                    Some("cluster cursor older than relay ring"),
                );
            }
        }
    }

    async fn handle_ws(&self, req: &Request) -> Result<Response> {
        let app = routed_app(req);
        // Tokens minted before the server disabled the relay still verify;
        // refuse them so the client returns to the server's socket.
        if *self.disabled.borrow() {
            return Response::error("the server does not use the relay for this app", 409);
        }
        let secrets = self.app_secrets(&app);
        if secrets.is_empty() {
            return Response::error("PYLON_RELAY_SECRET not configured", 503);
        }
        let url = req.url()?;
        let since: Option<u64> = url
            .query_pairs()
            .find(|(k, _)| k == "since")
            .and_then(|(_, v)| v.parse().ok());
        // The blob rides in the `bearer.<blob>` WebSocket subprotocol,
        // NOT the URL query: a URL would land in CDN/proxy access logs,
        // and the blob is a live credential. Same envelope as the
        // machine WS's `bearer.<token>`, so TS and Swift reuse their
        // existing bearer path unchanged. Our blob charset (base64url +
        // '.' + hex) needs no percent decoding, but the clients still
        // encodeURIComponent it — a no-op here.
        //
        // Keep the FULL offered protocol string: a browser that offered
        // a subprotocol fails the handshake unless the 101 response
        // selects one, so we must echo it back below. (The machine WS
        // echoes it for the same reason.)
        let offered = req
            .headers()
            .get("Sec-WebSocket-Protocol")
            .ok()
            .flatten()
            .and_then(|hdr| {
                hdr.split(',')
                    .map(|s| s.trim())
                    .find(|p| p.starts_with("bearer."))
                    .map(str::to_string)
            });
        let Some(offered) = offered else {
            return Response::error("missing relay subprotocol", 401);
        };
        let token = offered["bearer.".len()..].to_string();
        let now = now_secs();
        let claims = secrets
            .iter()
            .find_map(|secret| pylon_auth::relay_blob::verify(secret, &app, &token, now).ok());
        let Some(claims) = claims else {
            return Response::error("relay token rejected", 401);
        };
        if self.ended.borrow().refuses(&claims) {
            return Response::error(
                "the access of this user changed; get a new relay token",
                401,
            );
        }

        // Connection id: wall-millis + per-instance counter. DOs are
        // single-threaded, so two upgrades can't race the counter; a
        // hibernation reset can't happen mid-burst, so ms+counter
        // never collides in practice.
        let id = {
            let mut n = self.conn_counter.borrow_mut();
            *n = n.wrapping_add(1);
            format!("{:x}-{:x}", Date::now().as_millis(), *n)
        };

        let pair = WebSocketPair::new()?;
        // Tagged + hibernation-compatible: the tag survives sleep, the
        // claims re-resolve from `conn:<id>` storage on wake.
        self.state
            .accept_websocket_with_tags(&pair.server, &[&format!("c:{id}")]);
        let claims_json = serde_json::to_string(&claims).unwrap_or_default();
        let _ = self
            .state
            .storage()
            .put(&format!("conn:{id}"), claims_json)
            .await;
        self.conns.borrow_mut().insert(id, claims.clone());
        // Registered for fan-out, with no await before the replay below:
        // the ready frame comes first.
        let ready = if self.order.borrow().is_ordered() {
            pylon_sync::SYNC_READY_ORDERED_FRAME
        } else {
            pylon_sync::SYNC_READY_FRAME
        };
        let _ = pair.server.send_with_str(ready);

        // Cursor catch-up before live frames.
        if let Some(since) = since {
            self.replay_since(&pair.server, &claims, since);
        }
        // Echo the selected subprotocol on the 101 — browsers abort the
        // handshake otherwise. Non-fatal if the header can't be set
        // (native clients tolerate a missing echo).
        let mut resp = Response::from_websocket(pair.client)?;
        let _ = resp.headers_mut().set("Sec-WebSocket-Protocol", &offered);
        Ok(resp)
    }

    /// Claims for a live socket, from the in-memory map or (after a
    /// hibernation wake that raced `hydrate`) from `conn:<id>` storage.
    async fn claims_for(&self, ws: &worker::WebSocket) -> Option<RelayAuthClaims> {
        let id = conn_id_of(&self.state, ws)?;
        if let Some(c) = self.conns.borrow().get(&id) {
            return Some(c.clone());
        }
        let stored: String = self.state.storage().get(&format!("conn:{id}")).await.ok()?;
        let claims: RelayAuthClaims = serde_json::from_str(&stored).ok()?;
        self.conns.borrow_mut().insert(id, claims.clone());
        Some(claims)
    }

    /// Replay ring events after `since` to one socket, filtered. A
    /// cursor below the ring closes 4410 — the client must pull from
    /// the machine (deep history stays on the origin).
    fn replay_since(&self, ws: &worker::WebSocket, claims: &RelayAuthClaims, since: u64) {
        let filter = self.filter.borrow();
        let Some(filter) = filter.as_ref() else {
            return;
        };
        let auth = claims.clone().into_auth_context();
        let ring = self.ring.borrow();
        match ring.since(since) {
            Some(events) => {
                for ev in events {
                    if let Some(frame) = filter.wire_json_for(&auth, ev) {
                        if ws.send_with_str(&frame).is_err() {
                            let _ = ws.close(Some(CLOSE_RESYNC_REQUIRED), Some("resync required"));
                            return;
                        }
                    }
                }
            }
            None => {
                let _ = ws.close(
                    Some(CLOSE_RESYNC_REQUIRED),
                    Some("cursor older than relay ring; pull from origin"),
                );
            }
        }
    }

    /// Operational metadata (ring watermarks, socket count). HMAC-gated
    /// like push/manifest — an open endpoint would leak per-app seq
    /// watermarks and connection counts to any caller on a shared
    /// worker.
    async fn handle_status(&self, req: &mut Request) -> Result<Response> {
        let app = routed_app(req);
        if let Err(resp) = self.verified_body(req, &app).await {
            return Ok(resp);
        }
        let ring = self.ring.borrow();
        let cluster_ring = self.cluster_ring.borrow();
        let sockets = self.state.get_websockets();
        let origin_sockets = sockets
            .iter()
            .filter(|ws| origin_id_of(&self.state, ws).is_some())
            .count();
        Response::from_json(&serde_json::json!({
            "has_manifest": self.filter.borrow().is_some(),
            "ring_len": ring.len(),
            "oldest_seq": ring.oldest_seq(),
            "latest_seq": ring.latest_seq(),
            "ring_floor": ring.floor(),
            "ring_capacity": RING_CAPACITY,
            "through": self.order.borrow().through(),
            "pending": self.order.borrow().pending_len(),
            "sockets": sockets.len(),
            "cluster": {
                "ring_len": cluster_ring.len(),
                "oldest_seq": cluster_ring.oldest_seq(),
                "latest_seq": cluster_ring.latest_seq(),
                "ring_capacity": CLUSTER_RING_CAPACITY,
                "origin_sockets": origin_sockets,
            },
        }))
    }
}
