//! WebAssembly shards: the arena guest from `crates/shard-guest/examples`
//! under the real tick code, plus module checks on hand-written modules.
//!
//! Needs the `wasm32-unknown-unknown` target
//! (`rustup target add wasm32-unknown-unknown`).

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pylon_realtime::{
    DynShard, FrameKind, InputRejection, Shard, ShardAuth, ShardConfig, ShardError, ShardTicket,
    SnapshotFormat, SubscriberId,
};
use pylon_runtime::shard_wasm::{
    CreateError, LeaseClock, TransferError, WasmLimits, WasmShardHost, WasmShardKind, WasmSim,
};
use serde_json::{json, Value};

/// Build the guest examples once per test binary.
fn build_guests() -> &'static std::path::Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        // A target dir of its own, so this build never waits on the lock the
        // outer `cargo test` holds.
        let target_dir = root.join("target/shard-guest-tests");
        let status = Command::new(env!("CARGO"))
            .current_dir(&root)
            .args([
                "build",
                "-p",
                "pylon-shard-guest",
                "--examples",
                "--release",
                "--target",
                "wasm32-unknown-unknown",
                "--target-dir",
            ])
            .arg(&target_dir)
            .status()
            .expect("run cargo");
        assert!(
            status.success(),
            "building the guest examples failed; is wasm32-unknown-unknown installed?"
        );
        target_dir.join("wasm32-unknown-unknown/release/examples")
    })
}

fn guest_wasm(name: &str) -> Vec<u8> {
    std::fs::read(build_guests().join(format!("{name}.wasm"))).expect("read the guest module")
}

fn arena_wasm() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| guest_wasm("arena"))
}

fn config(format: SnapshotFormat) -> ShardConfig {
    ShardConfig {
        tick_rate_hz: 20,
        idle_ticks_before_shutdown: 0,
        snapshot_format: format,
        ..Default::default()
    }
}

fn kind(format: SnapshotFormat, limits: WasmLimits) -> WasmShardKind {
    WasmShardKind::compile("arena", arena_wasm(), config(format), limits).unwrap()
}

fn shard(format: SnapshotFormat, params: Value) -> Arc<Shard<WasmSim>> {
    let k = kind(format, WasmLimits::default());
    let sim = k.instantiate("a1", &params).unwrap();
    Shard::new("a1", sim, k.config().clone())
}

fn user(id: &str) -> ShardAuth {
    ShardAuth {
        user_id: Some(id.into()),
        ..Default::default()
    }
}

fn join(s: &Arc<Shard<WasmSim>>, id: &str) -> Arc<pylon_realtime::OutboundQueue> {
    DynShard::add_queued_subscriber(s.as_ref(), SubscriberId::new(id), &user(id)).unwrap()
}

fn send(s: &Arc<Shard<WasmSim>>, id: &str, body: Value) -> Result<u64, InputRejection> {
    DynShard::push_input_envelope(
        s.as_ref(),
        SubscriberId::new(id),
        SnapshotFormat::Json,
        body.to_string().as_bytes(),
        &user(id),
    )
}

/// The newest snapshot in the queue, decoded, and any rejections before it.
fn drain(q: &pylon_realtime::OutboundQueue, format: SnapshotFormat) -> (Value, Vec<Value>, u64) {
    let decode = |b: &[u8]| -> Value {
        match format {
            SnapshotFormat::MessagePack => rmp_serde::from_slice(b).unwrap(),
            _ => serde_json::from_slice(b).unwrap(),
        }
    };
    let mut snap = Value::Null;
    let mut ack = 0;
    let mut rejections = Vec::new();
    while let Some(f) = q.pop() {
        match f.kind {
            FrameKind::Snapshot => {
                snap = decode(&f.bytes);
                ack = f.ack;
            }
            FrameKind::InputRejected => rejections.push(decode(&f.bytes)),
            FrameKind::Replication | FrameKind::Datagram => {
                panic!("the arena guest sends snapshots")
            }
            FrameKind::Transfer => panic!("no transfer in this test"),
        }
    }
    (snap, rejections, ack)
}

#[test]
fn inputs_ticks_and_snapshots_in_json() {
    let s = shard(SnapshotFormat::Json, json!({ "label": "north" }));
    let q = join(&s, "u1");
    for seq in 1..=3 {
        send(
            &s,
            "u1",
            json!({ "input": { "move": { "dx": 1, "dy": 2 } }, "client_seq": seq }),
        )
        .unwrap();
    }
    s.run_tick();
    let (snap, rejections, ack) = drain(&q, SnapshotFormat::Json);
    assert!(rejections.is_empty(), "{rejections:?}");
    assert_eq!(ack, 3);
    assert_eq!(snap["label"], "north");
    assert_eq!(snap["players"], json!([{ "id": "u1", "x": 3, "y": 6 }]));
    // Fixed timestep: one tick at 20 Hz is 50 ms.
    assert_eq!(snap["elapsed_ms"], 50);
}

#[test]
fn msgpack_shard_takes_json_and_binary_inputs() {
    let s = shard(SnapshotFormat::MessagePack, json!({}));
    let q = join(&s, "u1");
    // A JSON text frame is re-encoded for the module.
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 2, "dy": 0 } }, "client_seq": 1 }),
    )
    .unwrap();
    // A binary frame in the shard's codec passes through.
    let bin = rmp_serde::to_vec_named(
        &json!({ "input": { "move": { "dx": 0, "dy": 5 } }, "client_seq": 2 }),
    )
    .unwrap();
    DynShard::push_input_envelope(
        s.as_ref(),
        SubscriberId::new("u1"),
        SnapshotFormat::MessagePack,
        &bin,
        &user("u1"),
    )
    .unwrap();
    s.run_tick();
    let (snap, _, ack) = drain(&q, SnapshotFormat::MessagePack);
    assert_eq!(ack, 2);
    assert_eq!(snap["players"], json!([{ "id": "u1", "x": 2, "y": 5 }]));
}

#[test]
fn a_refused_input_comes_back_as_a_rejection() {
    let s = shard(SnapshotFormat::Json, json!({}));
    let q = join(&s, "u1");
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 99, "dy": 0 } }, "client_seq": 7 }),
    )
    .unwrap();
    // An input the module cannot decode is refused before it is queued.
    let bad = send(
        &s,
        "u1",
        json!({ "input": { "teleport": {} }, "client_seq": 8 }),
    )
    .unwrap_err();
    assert_eq!(bad.code, "unauthorized");
    assert!(bad.message.contains("invalid input"), "{}", bad.message);
    s.run_tick();
    let (snap, rejections, ack) = drain(&q, SnapshotFormat::Json);
    assert_eq!(ack, 7);
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0]["code"], "apply_failed");
    assert_eq!(rejections[0]["client_seq"], 7);
    // The guest's error text, exactly as the module returned it.
    assert_eq!(rejections[0]["message"], "move (99, 0) is too far");
    assert_eq!(snap["players"], json!([]));
    assert!(s.is_running());
}

#[test]
fn snapshot_for_hides_other_players() {
    let s = shard(SnapshotFormat::Json, json!({ "fog": true }));
    let q1 = join(&s, "u1");
    let q2 = join(&s, "u2");
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 1, "dy": 1 } } }),
    )
    .unwrap();
    send(
        &s,
        "u2",
        json!({ "input": { "move": { "dx": 2, "dy": 2 } } }),
    )
    .unwrap();
    s.run_tick();
    let (a, _, _) = drain(&q1, SnapshotFormat::Json);
    let (b, _, _) = drain(&q2, SnapshotFormat::Json);
    assert_eq!(a["players"], json!([{ "id": "u1", "x": 1, "y": 1 }]));
    assert_eq!(b["players"], json!([{ "id": "u2", "x": 2, "y": 2 }]));
}

#[test]
fn interest_management_runs_in_the_module() {
    let s = shard(SnapshotFormat::Json, json!({ "view_radius": 20.0 }));
    let names = ["u1", "u2", "ghost", "u3"];
    let queues: Vec<_> = names.iter().map(|n| join(&s, n)).collect();
    // A seer watches from u1's position and sees ghosts.
    let seer = DynShard::add_queued_subscriber(
        s.as_ref(),
        SubscriberId::new("seer-u1"),
        &ShardAuth::admin(),
    )
    .unwrap();
    let mv = |who: &str, dx: i64, dy: i64| {
        send(
            &s,
            who,
            json!({ "input": { "move": { "dx": dx, "dy": dy } } }),
        )
        .unwrap();
    };
    mv("u1", 1, 1);
    mv("u2", 2, 2);
    mv("ghost", 5, 5);
    for _ in 0..10 {
        mv("u3", 10, 0); // ends at (100, 0), out of everyone's range
    }
    // Ten inputs per subscriber fit the per-tick limit, so one tick applies
    // them all; the second tick snapshots the final positions.
    s.run_tick();
    s.run_tick();

    let ids = |q: &Arc<pylon_realtime::OutboundQueue>| -> (Vec<String>, Arc<[u8]>) {
        let mut last = None;
        while let Some(f) = q.pop() {
            if f.kind == FrameKind::Snapshot {
                last = Some(f.bytes);
            }
        }
        let bytes = last.expect("a snapshot");
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        let mut names: Vec<String> = v["players"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        (names, bytes)
    };
    let (u1, b1) = ids(&queues[0]);
    let (u2, b2) = ids(&queues[1]);
    let (ghost, _) = ids(&queues[2]);
    let (u3, _) = ids(&queues[3]);
    let (seen_by_seer, _) = ids(&seer);
    // The ghost is in range of u1 and u2 but hidden from them.
    assert_eq!(u1, vec!["u1", "u2"]);
    assert_eq!(u2, vec!["u1", "u2"]);
    assert_eq!(seen_by_seer, vec!["ghost", "u1", "u2"]);
    assert_eq!(ghost, vec!["u1", "u2"]);
    assert_eq!(u3, vec!["u3"]);
    // u1 and u2 see the same players: one snapshot, one encoding.
    assert!(Arc::ptr_eq(&b1, &b2));
}

#[test]
fn a_module_with_part_of_the_interest_exports_is_refused() {
    let wasm = full_module(
        1,
        "i32.const 0",
        r#"(func (export "pylon_interest") (result i32) i32.const 0)"#,
    );
    let err = WasmShardKind::compile(
        "half",
        &wasm,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(err.contains("but not all"), "{err}");
}

#[test]
fn authorization_hooks_run_in_the_module() {
    let s = shard(SnapshotFormat::Json, json!({}));
    // Default subscribe rule: the user id must be the subscriber id.
    let Err(err) =
        DynShard::add_queued_subscriber(s.as_ref(), SubscriberId::new("u2"), &user("u1"))
    else {
        panic!("u1 subscribed as u2");
    };
    assert!(
        matches!(err, ShardError::Unauthorized(ref m) if m.contains("does not match")),
        "{err:?}"
    );

    // A ticket admits a subscriber; the arena refuses inputs from a
    // spectator ticket.
    let spectator = ShardAuth {
        user_id: Some("u9".into()),
        ticket: Some(ShardTicket {
            origin: Default::default(),
            shard: "a1".into(),
            sid: "watcher".into(),
            user_id: Some("u9".into()),
            exp: u64::MAX,
            iat: 0,
            claims: json!({ "role": "spectator" }),
        }),
        ..Default::default()
    };
    DynShard::add_queued_subscriber(s.as_ref(), SubscriberId::new("watcher"), &spectator).unwrap();
    let rejection = DynShard::push_input_envelope(
        s.as_ref(),
        SubscriberId::new("watcher"),
        SnapshotFormat::Json,
        br#"{"input":{"move":{"dx":1,"dy":1}},"client_seq":1}"#,
        &spectator,
    )
    .unwrap_err();
    assert_eq!(rejection.code, "unauthorized");
    assert!(rejection.message.contains("spectators"));
}

#[test]
fn a_panic_stops_the_shard_with_its_message() {
    let s = shard(SnapshotFormat::Json, json!({}));
    let q = join(&s, "u1");
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 1, "dy": 1 } } }),
    )
    .unwrap();
    s.run_tick();
    drain(&q, SnapshotFormat::Json);
    send(&s, "u1", json!({ "input": "panic" })).unwrap();
    s.run_tick();
    assert!(!s.is_running());
    let failure = s.with_state(|sim| sim.failure()).unwrap();
    assert!(failure.contains("asked to panic"), "{failure}");
    // The last frame is null, never a stale snapshot that might hold what
    // a per-subscriber snapshot hid; then the connection closes.
    let (snap, _, _) = drain(&q, SnapshotFormat::Json);
    assert_eq!(snap, Value::Null);
    assert!(q.is_closed());
}

#[test]
fn a_tick_past_its_budget_stops_the_shard() {
    let k = kind(
        SnapshotFormat::Json,
        WasmLimits {
            budget: Duration::from_millis(50),
            ..Default::default()
        },
    );
    let s = Shard::new(
        "a1",
        k.instantiate("a1", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    send(&s, "u1", json!({ "input": "spin" })).unwrap();
    let start = Instant::now();
    s.run_tick();
    let took = start.elapsed();
    assert!(took < Duration::from_secs(2), "the spin ran for {took:?}");
    assert!(!s.is_running());
    let failure = s.with_state(|sim| sim.failure()).unwrap();
    assert!(failure.contains("time budget"), "{failure}");
}

/// The budget counts the module's CPU time, not wall time: host work in the
/// tick between the module's calls (here a hook that sleeps) and time the
/// thread waits for a CPU do not use it up.
#[test]
fn host_time_in_a_tick_does_not_count_against_the_budget() {
    let k = kind(
        SnapshotFormat::Json,
        WasmLimits {
            budget: Duration::from_millis(50),
            ..Default::default()
        },
    );
    let s = Shard::new(
        "a1",
        k.instantiate("a1", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    // The hook runs after the module's `tick` and before its snapshots, in
    // the same tick budget.
    s.set_on_tick(|_, _| std::thread::sleep(Duration::from_millis(200)));
    for _ in 0..3 {
        send(
            &s,
            "u1",
            json!({ "input": { "move": { "dx": 1, "dy": 0 } } }),
        )
        .unwrap();
        s.run_tick();
    }
    assert!(s.is_running(), "{:?}", s.with_state(|sim| sim.failure()));
}

#[test]
fn one_players_inputs_do_not_use_up_the_ticks_budget() {
    let kind_with = |ms: u64| {
        kind(
            SnapshotFormat::Json,
            WasmLimits {
                budget: Duration::from_millis(ms),
                ..Default::default()
            },
        )
    };
    // Calibrate: iterations that take about 50 ms on this machine. The
    // fastest of three probes, so a noisy runner does not inflate it.
    let probe = kind_with(10_000);
    let s = Shard::new(
        "p",
        probe.instantiate("p", &json!({})).unwrap(),
        probe.config().clone(),
    );
    join(&s, "u1");
    let probe_iters: u64 = 20_000_000;
    let mut fastest = Duration::MAX;
    for _ in 0..3 {
        send(
            &s,
            "u1",
            json!({ "input": { "burn": { "iters": probe_iters } } }),
        )
        .unwrap();
        let start = Instant::now();
        s.run_tick();
        fastest = fastest.min(start.elapsed());
    }
    let per_iter = fastest.as_secs_f64() / probe_iters as f64;
    let iters = (0.050 / per_iter) as u64;

    // 32 inputs of ~50 ms in one tick (~1.6 s) against a 400 ms budget:
    // the player's share stops them after one, and the rest wait.
    let k = kind_with(400);
    let s = Shard::new(
        "a1",
        k.instantiate("a1", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    for _ in 0..32 {
        send(&s, "u1", json!({ "input": { "burn": { "iters": iters } } })).unwrap();
    }
    let mut left = 32;
    while left > 0 {
        s.run_tick();
        assert!(s.is_running(), "{:?}", s.with_state(|sim| sim.failure()));
        let now = s.input_queue_len();
        assert!(now < left && left - now < 8, "{left} to {now}");
        left = now;
    }

    // One such input per tick runs fine, tick after tick (8x margin).
    let s = Shard::new(
        "a2",
        k.instantiate("a2", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    for _ in 0..8 {
        send(&s, "u1", json!({ "input": { "burn": { "iters": iters } } })).unwrap();
        s.run_tick();
    }
    assert!(s.is_running(), "{:?}", s.with_state(|sim| sim.failure()));
}

#[test]
fn memory_past_the_cap_stops_the_shard() {
    let k = kind(
        SnapshotFormat::Json,
        WasmLimits {
            memory_bytes: 16 << 20,
            ..Default::default()
        },
    );
    let s = Shard::new(
        "a1",
        k.instantiate("a1", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    send(&s, "u1", json!({ "input": "grow" })).unwrap();
    s.run_tick();
    assert!(!s.is_running());
    let failure = s.with_state(|sim| sim.failure()).unwrap();
    assert!(
        failure.contains("trapped") && failure.contains("memory"),
        "{failure}"
    );
}

#[test]
fn a_trap_in_an_authorize_hook_stops_an_idle_event_driven_shard() {
    let k = WasmShardKind::compile(
        "arena",
        arena_wasm(),
        ShardConfig {
            tick_rate_hz: 0,
            idle_ticks_before_shutdown: 0,
            snapshot_format: SnapshotFormat::Json,
            ..Default::default()
        },
        WasmLimits::default(),
    )
    .unwrap();
    let s = Shard::new(
        "ev",
        k.instantiate("ev", &json!({})).unwrap(),
        k.config().clone(),
    );
    let q = join(&s, "u1");
    let rejection = send(&s, "u1", json!({ "input": "trap_auth" })).unwrap_err();
    assert_eq!(rejection.code, "unauthorized");
    // No tick ran, and none would: the shard stops at once and its
    // subscribers' queues close so their transports disconnect.
    assert!(!s.is_running());
    assert!(q.is_closed());
    assert!(s
        .with_state(|sim| sim.failure())
        .unwrap()
        .contains("authorize_input"));
}

#[test]
fn a_failed_subscriber_snapshot_never_falls_back_to_the_broadcast() {
    // Fog: each subscriber sees only itself. The broadcast (all players) is
    // cached once; then the module panics.
    let s = shard(SnapshotFormat::Json, json!({ "fog": true }));
    let q1 = join(&s, "u1");
    join(&s, "u2");
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 1, "dy": 1 } } }),
    )
    .unwrap();
    send(
        &s,
        "u2",
        json!({ "input": { "move": { "dx": 2, "dy": 2 } } }),
    )
    .unwrap();
    s.run_tick();
    let all = s.snapshot(); // the broadcast, with both players
    assert!(String::from_utf8_lossy(all.bytes()).contains("u2"));
    while q1.pop().is_some() {}
    send(&s, "u1", json!({ "input": "panic" })).unwrap();
    s.run_tick();
    let mut frames = Vec::new();
    while let Some(f) = q1.pop() {
        frames.push(String::from_utf8_lossy(&f.bytes).into_owned());
    }
    assert!(frames.iter().all(|f| !f.contains("u2")), "{frames:?}");
}

#[test]
fn a_finished_module_stops_the_shard() {
    let s = shard(SnapshotFormat::Json, json!({}));
    join(&s, "u1");
    send(&s, "u1", json!({ "input": "finish" })).unwrap();
    s.run_tick();
    assert!(!s.is_running());
    assert_eq!(s.with_state(|sim| sim.failure()), None);
}

#[test]
fn identical_inputs_give_identical_snapshots() {
    let run = || {
        let s = shard(SnapshotFormat::MessagePack, json!({}));
        let q = join(&s, "u1");
        for i in 0..50 {
            send(
                &s,
                "u1",
                json!({ "input": { "move": { "dx": i % 7 - 3, "dy": i % 5 - 2 } } }),
            )
            .unwrap();
            s.run_tick();
        }
        let mut last = None;
        while let Some(f) = q.pop() {
            last = Some(f.bytes);
        }
        last.unwrap()
    };
    assert_eq!(run(), run());
}

#[test]
fn host_creates_limits_and_stops_shards() {
    let host = WasmShardHost::new(vec![kind(
        SnapshotFormat::Json,
        WasmLimits {
            max_instances: 2,
            ..Default::default()
        },
    )]);
    let info = host.create("arena", "m1", &json!({})).unwrap();
    assert_eq!((info.kind.as_str(), info.running), ("arena", true));
    assert_eq!(
        host.create("arena", "m1", &json!({})).unwrap_err(),
        CreateError::Exists("m1".into())
    );
    host.create("arena", "m2", &json!({})).unwrap();
    assert!(matches!(
        host.create("arena", "m3", &json!({})),
        Err(CreateError::LimitReached { max: 2, .. })
    ));
    assert!(matches!(
        host.create("nope", "m3", &json!({})),
        Err(CreateError::UnknownKind(_))
    ));
    assert!(matches!(
        host.create("arena", "bad id", &json!({})),
        Err(CreateError::InvalidId(_))
    ));
    // The module's init can refuse its params.
    host.stop("m2");
    match host.create("arena", "m3", &json!({ "label": "" })) {
        Err(CreateError::Init(why)) => assert!(why.contains("label must not be empty"), "{why}"),
        other => panic!("expected an init failure, got {other:?}"),
    }
    // Stopping frees a slot, and the tick loop runs the shard.
    host.create("arena", "m3", &json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let m1 = host.info("m1").unwrap();
    assert!(m1.tick > 0, "{m1:?}");
    assert!(host.stop("m1"));
    assert!(host.info("m1").is_none());
    assert_eq!(
        host.list()
            .iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m3"]
    );
    host.stop_all();
}

fn wat_module(body: &str) -> Vec<u8> {
    wat::parse_str(body).unwrap()
}

#[test]
fn modules_with_other_imports_or_missing_exports_are_refused() {
    let wasi = wat_module(
        r#"(module (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
                   (memory (export "memory") 1))"#,
    );
    let err = WasmShardKind::compile(
        "w",
        &wasi,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(err.contains("may import only pylon.log"), "{err}");

    let empty = wat_module(r#"(module (memory (export "memory") 1))"#);
    let err = WasmShardKind::compile(
        "e",
        &empty,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(
        err.contains("missing exports") && err.contains("pylon_tick"),
        "{err}"
    );

    let err = WasmShardKind::compile(
        "b",
        b"not wasm",
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(err.contains("invalid WebAssembly"), "{err}");

    let err = WasmShardKind::compile(
        "c",
        arena_wasm(),
        config(SnapshotFormat::Bincode),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(err.contains("bincode"), "{err}");
}

/// A module with every export. `abi` is what pylon_shard_abi returns;
/// `apply_input` is the body of pylon_apply_input (returns i32); `extra` is
/// added at module level.
fn full_module(abi: i32, apply_input: &str, extra: &str) -> Vec<u8> {
    let mut exports = String::new();
    for (name, sig) in [
        ("pylon_shard_abi", format!("(result i32) i32.const {abi}")),
        (
            "pylon_scratch",
            "(param i32) (result i32) i32.const 1024".into(),
        ),
        ("pylon_output_ptr", "(result i32) i32.const 0".into()),
        ("pylon_output_len", "(result i32) i32.const 0".into()),
        (
            "pylon_init",
            "(param i32 i32 i32) (result i32) i32.const 0".into(),
        ),
        (
            "pylon_apply_input",
            format!("(param i32 i32 i32 i32) (result i32) {apply_input}"),
        ),
        ("pylon_tick", "(param i64)".into()),
        ("pylon_snapshot", "(result i32) i32.const 0".into()),
        (
            "pylon_snapshot_for",
            "(param i32 i32) (result i32) i32.const 2".into(),
        ),
        ("pylon_is_finished", "(result i32) i32.const 0".into()),
        (
            "pylon_authorize_subscribe",
            "(param i32 i32 i32 i32) (result i32) i32.const 0".into(),
        ),
        (
            "pylon_authorize_input",
            "(param i32 i32 i32 i32 i32 i32) (result i32) i32.const 0".into(),
        ),
    ] {
        exports.push_str(&format!("(func (export \"{name}\") {sig})\n"));
    }
    wat_module(&format!(
        "(module (memory (export \"memory\") 1) {extra} {exports})"
    ))
}

#[test]
fn a_module_that_claims_another_abi_is_refused() {
    let wasm = full_module(2, "i32.const 0", "");
    let k = WasmShardKind::compile(
        "v2",
        &wasm,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    let err = k.instantiate("x", &json!({})).err().unwrap();
    assert!(err.contains("shard ABI 2"), "{err}");
}

#[test]
fn deep_recursion_on_a_small_stack_stops_the_shard_not_the_process() {
    // Recursion on the native wasm stack, not a shadow stack in memory.
    let wasm = full_module(
        1,
        "i32.const 0 call $down drop i32.const 0",
        "(func $down (param i32) (result i32) local.get 0 i32.const 1 i32.add call $down)",
    );
    let k = WasmShardKind::compile(
        "deep",
        &wasm,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    let s = Shard::new(
        "d",
        k.instantiate("d", &json!({})).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    send(&s, "u1", json!({ "input": 1 })).unwrap();
    // HTTP workers that run authorize hooks have 512 KiB stacks.
    let s2 = Arc::clone(&s);
    std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(move || s2.run_tick())
        .unwrap()
        .join()
        .unwrap();
    assert!(!s.is_running());
    let failure = s.with_state(|sim| sim.failure()).unwrap();
    assert!(failure.contains("call stack exhausted"), "{failure}");
}

// ---------------------------------------------------------------------------
// Entity replication in a WebAssembly shard (the `field` guest)
// ---------------------------------------------------------------------------

fn field(params: Value) -> Arc<Shard<WasmSim>> {
    let k = WasmShardKind::compile(
        "field",
        &guest_wasm("field"),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    let sim = k.instantiate("f1", &params).unwrap();
    Shard::new("f1", sim, k.config().clone())
}

fn apply_all(q: &pylon_realtime::OutboundQueue, table: &mut pylon_realtime::ReplicaTable) -> bool {
    let mut full = false;
    while let Some(f) = q.pop() {
        if f.kind == FrameKind::Replication {
            full |= table.apply(&f.bytes).unwrap().full;
        }
    }
    full
}

fn range(params: Value) -> Arc<Shard<WasmSim>> {
    let k = WasmShardKind::compile(
        "range",
        &guest_wasm("range"),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    let sim = k.instantiate("r1", &params).unwrap();
    Shard::new("r1", sim, k.config().clone())
}

/// Apply the queued frames; return the messages of the inputs refused.
fn frames_and_refusals(
    q: &pylon_realtime::OutboundQueue,
    table: &mut pylon_realtime::ReplicaTable,
) -> Vec<String> {
    let mut refused = Vec::new();
    while let Some(f) = q.pop() {
        match f.kind {
            FrameKind::Replication => {
                table.apply(&f.bytes).unwrap();
            }
            FrameKind::InputRejected => {
                let v: Value = serde_json::from_slice(&f.bytes).unwrap();
                refused.push(v["message"].as_str().unwrap_or_default().to_string());
            }
            _ => {}
        }
    }
    refused
}

#[test]
fn a_wasm_shard_checks_a_shot_against_what_the_shooter_drew() {
    // The target moves 2 units a tick: frames for ticks 1-20 put it at x = 2 * tick.
    let s = range(json!({ "history": 10 }));
    let q = join(&s, "p1");
    let mut table = pylon_realtime::ReplicaTable::new();
    for _ in 0..20 {
        s.run_tick();
        assert!(frames_and_refusals(&q, &mut table).is_empty());
    }
    // The client drew tick 18 (its interpolation delay behind) and aimed at
    // the target there, x = 36. With its view tick, the shot hits.
    send(
        &s,
        "p1",
        json!({ "input": { "shoot": [36.0, 0.0] }, "client_seq": 1, "view_tick": 18.0 }),
    )
    .unwrap();
    // Halfway between ticks 18 and 19: x = 37.
    send(
        &s,
        "p1",
        json!({ "input": { "shoot": [37.0, 0.0] }, "client_seq": 2, "view_tick": 18.5 }),
    )
    .unwrap();
    // Without a view tick, the shard checks where the target is now (x = 40).
    send(
        &s,
        "p1",
        json!({ "input": { "shoot": [36.0, 0.0] }, "client_seq": 3 }),
    )
    .unwrap();
    // A view tick further back than the history is clamped to it (tick 10,
    // x = 20): aiming at tick 2 (x = 4) misses.
    send(
        &s,
        "p1",
        json!({ "input": { "shoot": [4.0, 0.0] }, "client_seq": 4, "view_tick": 2.0 }),
    )
    .unwrap();
    s.run_tick();
    let refused = frames_and_refusals(&q, &mut table);
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(refused.iter().all(|m| m.starts_with("miss")), "{refused:?}");
}

#[test]
fn a_wasm_shard_without_history_ignores_view_ticks() {
    let s = range(json!({ "history": 0 }));
    let q = join(&s, "p1");
    let mut table = pylon_realtime::ReplicaTable::new();
    for _ in 0..20 {
        s.run_tick();
        frames_and_refusals(&q, &mut table);
    }
    send(
        &s,
        "p1",
        json!({ "input": { "shoot": [36.0, 0.0] }, "client_seq": 1, "view_tick": 18.0 }),
    )
    .unwrap();
    s.run_tick();
    let refused = frames_and_refusals(&q, &mut table);
    assert_eq!(refused.len(), 1, "{refused:?}");
}

#[test]
fn a_module_importing_something_the_host_lacks_is_refused() {
    // The host provides pylon.log, pylon.view_position, and pylon.view_near.
    let module = wat::parse_str(
        r#"(module (import "pylon" "view_everything" (func)) (memory (export "memory") 1))"#,
    )
    .unwrap();
    let err = WasmShardKind::compile(
        "bad",
        &module,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(err.contains("pylon.view_everything"), "{err}");
}

#[test]
fn a_wasm_shard_replicates_its_store_with_interest_and_stealth() {
    let s = field(json!({ "units": 40, "radius": 12.0 }));
    assert!(DynShard::replicates(s.as_ref()));
    let plain = join(&s, "u5");
    let seer = DynShard::add_queued_subscriber(
        s.as_ref(),
        SubscriberId::new("seer1"),
        &ShardAuth::admin(),
    )
    .unwrap();
    let (mut tp, mut ts) = (
        pylon_realtime::ReplicaTable::new(),
        pylon_realtime::ReplicaTable::new(),
    );
    let mut seer_saw_zero = false;
    for tick in 0..40 {
        if tick == 10 {
            send(&s, "u5", json!({ "input": { "hp": [6, 42] } })).unwrap();
        }
        if tick == 20 {
            send(&s, "u5", json!({ "input": { "despawn": 7 } })).unwrap();
        }
        s.run_tick();
        assert!(!apply_all(&plain, &mut tp) || tick == 0);
        apply_all(&seer, &mut ts);
        // The stealthed unit never reaches the plain subscriber.
        assert!(!tp.entities.contains_key(&0));
        seer_saw_zero |= ts.entities.contains_key(&0);
        // Far units are out of the plain subscriber's view.
        assert!(!tp.entities.contains_key(&39));
    }
    assert!(seer_saw_zero);
    // The component change and the despawn arrived; positions track the
    // module's (unit 5 is at the center of its own view).
    assert_eq!(tp.entities[&6].components[&1], vec![42]);
    assert!(!tp.entities.contains_key(&7));
    assert!(tp.pos(5).is_some());
}

#[test]
fn a_wasm_replicating_shard_sends_a_baseline_to_a_reconnect() {
    let s = field(json!({ "units": 5 }));
    let q = join(&s, "u1");
    let mut t = pylon_realtime::ReplicaTable::new();
    s.run_tick();
    assert!(apply_all(&q, &mut t));
    assert_eq!(t.entities.len(), 4); // unit 0 is stealthed
    s.run_tick();
    assert!(!apply_all(&q, &mut t));
    assert!(s.remove_queued_subscriber(&q));
    let again = join(&s, "u1");
    let mut fresh = pylon_realtime::ReplicaTable::new();
    s.run_tick();
    assert!(apply_all(&again, &mut fresh));
    assert_eq!(fresh.entities.len(), 4);
}

#[test]
fn a_guest_that_swaps_in_a_new_store_resends_everything() {
    let s = field(json!({ "units": 5 }));
    let q = join(&s, "u1");
    let mut t = pylon_realtime::ReplicaTable::new();
    s.run_tick();
    apply_all(&q, &mut t);
    assert_eq!(t.entities.len(), 4);
    // Ids 0..3 come back in a new store, at new positions.
    send(&s, "u1", json!({ "input": { "reset": 3 } })).unwrap();
    s.run_tick();
    s.run_tick();
    apply_all(&q, &mut t);
    let ids: Vec<u64> = t.entities.keys().copied().collect();
    assert_eq!(ids, vec![1, 2]); // unit 0 stealthed; 3 and 4 gone
    for id in [1u64, 2] {
        let x = t.pos(id).unwrap()[0];
        // Units walk a circle of radius 2 around their center.
        assert!(
            (x - (1000.0 + id as f32 * 3.0)).abs() <= 2.01,
            "unit {id} at {x}"
        );
        assert_eq!(t.entities[&id].components[&1], vec![50]);
    }
}

#[test]
fn a_replicated_store_past_its_limit_stops_the_shard() {
    let k = WasmShardKind::compile(
        "field",
        &guest_wasm("field"),
        config(SnapshotFormat::Json),
        WasmLimits {
            max_replicated_entities: 20,
            ..Default::default()
        },
    )
    .unwrap();
    let s = Shard::new(
        "f1",
        k.instantiate("f1", &json!({ "units": 5 })).unwrap(),
        k.config().clone(),
    );
    join(&s, "u1");
    s.run_tick();
    assert!(s.is_running());
    send(&s, "u1", json!({ "input": { "flood": 50 } })).unwrap();
    s.run_tick();
    assert!(!s.is_running());
    let failure = s.with_state(|sim| sim.failure()).unwrap();
    assert!(failure.contains("past its limit"), "{failure}");
}

#[test]
fn the_host_registry_names_kinds_reports_numbers_and_stops_through_the_host() {
    use pylon_realtime::DynShardRegistry;
    let host = WasmShardHost::new(vec![kind(SnapshotFormat::Json, WasmLimits::default())]);
    host.create("arena", "m1", &json!({})).unwrap();
    let registry: &dyn DynShardRegistry = host.as_ref();
    assert_eq!(registry.kind("m1").as_deref(), Some("arena"));
    assert_eq!(registry.kind("nope"), None);
    assert_eq!(registry.failure("m1"), None);
    assert!(registry.get("m1").unwrap().is_running());
    // Stopping through the registry removes the host's bookkeeping too: the
    // kind's slot frees and the id can be created again.
    assert!(registry.stop("m1"));
    assert!(host.info("m1").is_none());
    assert!(registry.get("m1").is_none());
    assert!(!registry.stop("m1"));
    host.create("arena", "m1", &json!({})).unwrap();
}

#[test]
fn a_saved_shard_starts_again_where_it_was() {
    let k = kind(SnapshotFormat::Json, WasmLimits::default());
    assert!(k.saves_state());
    let params = json!({ "label": "north" });
    let s = Shard::new(
        "a1",
        k.instantiate("a1", &params).unwrap(),
        k.config().clone(),
    );
    let _q = join(&s, "u1");
    send(
        &s,
        "u1",
        json!({ "input": { "move": { "dx": 3, "dy": 4 } } }),
    )
    .unwrap();
    s.run_tick();
    let saved = s
        .with_state(|sim| sim.save())
        .unwrap()
        .expect("the arena saves");

    // Another instance, on another machine, from the saved bytes.
    let t = Shard::new(
        "a1",
        k.restore("a1", &params, &saved).unwrap(),
        k.config().clone(),
    );
    let q = join(&t, "u2");
    t.run_tick();
    let (snap, _, _) = drain(&q, SnapshotFormat::Json);
    assert_eq!(snap["label"], "north");
    assert_eq!(snap["players"], json!([{ "id": "u1", "x": 3, "y": 4 }]));

    // Bad bytes are the module's refusal, not a crash.
    let err = k.restore("a1", &params, b"not json").err().unwrap();
    assert!(err.contains("pylon_restore refused"), "{err}");
}

#[test]
fn a_lapsed_lease_refuses_every_call_and_interrupts_a_running_one() {
    // A budget far longer than the test, so only the lease can stop a call.
    let k = kind(
        SnapshotFormat::Json,
        WasmLimits {
            budget: Duration::from_secs(60),
            ..WasmLimits::default()
        },
    );
    let clock = Arc::new(LeaseClock::default());
    clock.set(Some(Instant::now() + Duration::from_secs(60)));
    k.set_lease_clock(Arc::clone(&clock));

    // A call running when the lease ends is interrupted.
    let s = Shard::new(
        "l1",
        k.instantiate("l1", &json!({})).unwrap(),
        k.config().clone(),
    );
    let _q = join(&s, "u1");
    send(
        &s,
        "u1",
        json!({ "input": { "burn": { "iters": u64::MAX } } }),
    )
    .unwrap();
    let lapse = {
        let clock = Arc::clone(&clock);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            clock.set(None);
        })
    };
    let started = Instant::now();
    s.run_tick();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    lapse.join().unwrap();
    let why = s.with_state(|sim| sim.failure()).unwrap();
    assert!(why.contains("lease"), "{why}");

    // A new instance cannot even start while the lease has lapsed, and the
    // error is the bare lease message (a module's own errors are prefixed),
    // which the host retries instead of marking the shard failed.
    let err = k.instantiate("l2", &json!({})).err().unwrap();
    assert_eq!(err, "this machine's lease on the shard directory lapsed");

    // A start function interrupted by the lease ending reports the lease,
    // not a time budget.
    let spinning = WasmShardKind::compile(
        "spin",
        &full_module(
            1,
            "i32.const 0",
            "(func $spin (loop $l (br $l))) (start $spin)",
        ),
        config(SnapshotFormat::Json),
        WasmLimits {
            budget: Duration::from_secs(60),
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let clock = Arc::new(LeaseClock::default());
    clock.set(Some(Instant::now() + Duration::from_millis(200)));
    spinning.set_lease_clock(Arc::clone(&clock));
    let started = Instant::now();
    let err = spinning.instantiate("s1", &json!({})).err().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(err, "this machine's lease on the shard directory lapsed");
}

#[test]
fn a_restored_arena_keeps_its_exact_time_and_its_end() {
    use pylon_realtime::SimState;
    let k = kind(SnapshotFormat::Json, WasmLimits::default());
    let params = json!({});

    // Time below a millisecond survives a save: two restores later, the
    // copy and the original agree after the same ticks.
    let mut original = k.instantiate("t1", &params).unwrap();
    original.tick(Duration::from_micros(1900));
    let mut copy = k
        .restore("t1", &params, &original.save().unwrap().unwrap())
        .unwrap();
    copy = k
        .restore("t1", &params, &copy.save().unwrap().unwrap())
        .unwrap();
    original.tick(Duration::from_micros(200));
    copy.tick(Duration::from_micros(200));
    assert_eq!(copy.save().unwrap(), original.save().unwrap());

    // A finished arena is still finished after a restore.
    let s = Shard::new(
        "t2",
        k.instantiate("t2", &params).unwrap(),
        k.config().clone(),
    );
    let _q = join(&s, "u1");
    send(&s, "u1", json!({ "input": "finish" })).unwrap();
    s.run_tick();
    let saved = s.with_state(|sim| sim.save()).unwrap().unwrap();
    assert!(k.restore("t2", &params, &saved).unwrap().is_finished());
}

#[test]
fn a_module_without_saved_state_saves_nothing_and_refuses_restore() {
    let k = WasmShardKind::compile(
        "field",
        &guest_wasm("field"),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    // The SDK exports the pair; the field guest keeps the default (none).
    assert!(k.saves_state());
    let sim = k.instantiate("f1", &json!({ "units": 3 })).unwrap();
    assert_eq!(sim.save().unwrap(), None);

    // A module that exports only half of the pair is refused.
    let half = full_module(
        1,
        "i32.const 0",
        r#"(func (export "pylon_save") (result i32) i32.const 3)"#,
    );
    let err = WasmShardKind::compile(
        "half",
        &half,
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .err()
    .unwrap();
    assert!(
        err.contains("pylon_save") && err.contains("pylon_restore"),
        "{err}"
    );

    // A module without the pair (built before saved state) saves nothing
    // and cannot restore.
    let old = WasmShardKind::compile(
        "old",
        &full_module(1, "i32.const 0", ""),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    assert!(!old.saves_state());
    assert_eq!(
        old.instantiate("o1", &json!({})).unwrap().save().unwrap(),
        None
    );
    assert!(old.restore("o1", &json!({}), b"{}").is_err());
}

// -- Moving players between shards ------------------------------------------

/// Held by the tests that use the shard directory in Postgres: their
/// machines are live in one directory, so one test's machine could adopt
/// another's shards.
static DIRECTORY_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn zone_host() -> Arc<WasmShardHost> {
    let kind = WasmShardKind::compile(
        "zone",
        &guest_wasm("zone"),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap();
    WasmShardHost::new(vec![kind])
}

fn dyn_shard(host: &Arc<WasmShardHost>, id: &str) -> Arc<dyn DynShard> {
    pylon_realtime::DynShardRegistry::get(host.as_ref(), id).expect("shard is running")
}

fn subscribe(
    host: &Arc<WasmShardHost>,
    shard: &str,
    sid: &str,
) -> Arc<pylon_realtime::OutboundQueue> {
    dyn_shard(host, shard)
        .add_queued_subscriber(SubscriberId::new(sid), &user(sid))
        .unwrap()
}

fn input(
    host: &Arc<WasmShardHost>,
    shard: &str,
    sid: &str,
    body: Value,
) -> Result<u64, InputRejection> {
    dyn_shard(host, shard).push_input_envelope(
        SubscriberId::new(sid),
        SnapshotFormat::Json,
        json!({ "input": body }).to_string().as_bytes(),
        &user(sid),
    )
}

/// The next snapshot on `q` that `ok` accepts, within 5 s. Transfer frames
/// are returned as `{"transfer": notice}`.
fn wait_frame(q: &pylon_realtime::OutboundQueue, ok: impl Fn(&Value) -> bool) -> Value {
    wait_frame_from(q, 0, ok)
}

/// [`wait_frame`] for frames of tick `min_tick` or later only.
fn wait_frame_from(
    q: &pylon_realtime::OutboundQueue,
    min_tick: u64,
    ok: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "no matching frame within 5 s");
        let Some(f) = q.pop_blocking(Duration::from_millis(200)) else {
            continue;
        };
        if f.tick < min_tick {
            continue;
        }
        let body: Value = serde_json::from_slice(&f.bytes).unwrap();
        let v = match f.kind {
            FrameKind::Transfer => json!({ "transfer": body }),
            FrameKind::Snapshot => body,
            _ => continue,
        };
        if ok(&v) {
            return v;
        }
    }
}

fn player(snap: &Value, sid: &str) -> Value {
    snap["players"][sid].clone()
}

#[test]
fn a_player_moves_between_zones_with_its_buffs_and_cooldowns() {
    let host = zone_host();
    host.create("zone", "z1", &json!({})).unwrap();
    host.create("zone", "z2", &json!({})).unwrap();
    let q = subscribe(&host, "z1", "p1");
    input(&host, "z1", "p1", json!("join")).unwrap();
    input(&host, "z1", "p1", json!({ "move": { "dx": 3 } })).unwrap();
    input(
        &host,
        "z1",
        "p1",
        json!({ "buff": { "name": "haste", "ms": 60000 } }),
    )
    .unwrap();
    input(
        &host,
        "z1",
        "p1",
        json!({ "cast": { "ability": "fireball", "cooldown_ms": 30000 } }),
    )
    .unwrap();
    input(&host, "z1", "p1", json!({ "hit": { "damage": 25 } })).unwrap();
    let before = player(&wait_frame(&q, |s| s["players"]["p1"]["hp"] == 75), "p1");

    let done = host.transfer("z1", "p1", "z2", Value::Null).unwrap();
    assert_eq!(done.shard, "z2");
    let ticket = pylon_runtime::shard_tickets::verify(&done.ticket).unwrap();
    assert_eq!((ticket.shard.as_str(), ticket.sid.as_str()), ("z2", "p1"));
    assert_eq!(ticket.user_id.as_deref(), Some("p1"));

    // The source's connection gets the transfer frame, last.
    let notice = wait_frame(&q, |v| v.get("transfer").is_some());
    assert_eq!(notice["transfer"]["shard"], "z2");
    assert_eq!(notice["transfer"]["ticket"], done.ticket.as_str());
    assert!(q.is_closed());

    // The player is in z2 with its state, and gone from z1.
    let q2 = subscribe(&host, "z2", "p1");
    let after = player(&wait_frame(&q2, |s| !s["players"]["p1"].is_null()), "p1");
    assert_eq!(after["hp"], 75);
    assert_eq!(after["x"], 3);
    assert_eq!(after["buffs"][0]["name"], "haste");
    for path in [
        &["buffs", "0", "remaining_ms"][..],
        &["cooldowns", "fireball"][..],
    ] {
        let path: Vec<&str> = path.to_vec();
        let get = |p: &Value| {
            let mut v = p.clone();
            for k in &path {
                v = match k.parse::<usize>() {
                    Ok(i) => v[i].clone(),
                    Err(_) => v[*k].clone(),
                };
            }
            v.as_i64().unwrap()
        };
        let (b, a) = (get(&before), get(&after));
        assert!(a <= b && a >= b - 3000, "{path:?}: {b} before, {a} after");
    }
    let o = subscribe(&host, "z1", "observer");
    let z1 = wait_frame(&o, |_| true);
    assert!(player(&z1, "p1").is_null(), "{z1}");

    // A connection that comes back to z1 as p1 gets the move again.
    let again = subscribe(&host, "z1", "p1");
    let repeated = wait_frame(&again, |v| v.get("transfer").is_some());
    assert_eq!(repeated["transfer"]["shard"], "z2");
    assert!(again.is_closed());

    // The cooldown came along: casting again is refused in z2.
    input(
        &host,
        "z2",
        "p1",
        json!({ "cast": { "ability": "fireball", "cooldown_ms": 1 } }),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "no rejection");
        if let Some(f) = q2.pop_blocking(Duration::from_millis(200)) {
            if f.kind == FrameKind::InputRejected {
                let r: Value = serde_json::from_slice(&f.bytes).unwrap();
                assert!(
                    r["message"].as_str().unwrap().contains("cooling down"),
                    "{r}"
                );
                break;
            }
        }
    }
}

#[test]
fn a_refused_transfer_leaves_the_player_in_the_source() {
    let host = zone_host();
    host.create("zone", "open", &json!({})).unwrap();
    host.create("zone", "shut", &json!({ "closed": true }))
        .unwrap();
    let q = subscribe(&host, "open", "p1");
    input(&host, "open", "p1", json!("join")).unwrap();
    input(
        &host,
        "open",
        "p1",
        json!({ "buff": { "name": "shield", "ms": 60000 } }),
    )
    .unwrap();
    input(&host, "open", "p1", json!({ "hit": { "damage": 10 } })).unwrap();
    wait_frame(&q, |s| s["players"]["p1"]["hp"] == 90);

    let err = host
        .transfer("open", "p1", "shut", Value::Null)
        .unwrap_err();
    assert!(matches!(err, TransferError::Refused(_)), "{err:?}");
    assert_eq!(err.code(), "SHARD_TRANSFER_REFUSED");
    assert!(err.to_string().contains("closed"), "{err}");
    let after = dyn_shard(&host, "open").tick_number() + 1;

    // Still in the source with its state, still connected, inputs accepted.
    let snap = wait_frame_from(&q, after, |_| true);
    assert_eq!(snap["players"]["p1"]["hp"], 90);
    assert_eq!(snap["players"]["p1"]["buffs"][0]["name"], "shield");
    assert!(!q.is_closed());
    input(&host, "open", "p1", json!({ "hit": { "damage": 1 } })).unwrap();
    wait_frame(&q, |s| s["players"]["p1"]["hp"] == 89);
    // Nothing arrived in the target.
    let o = subscribe(&host, "shut", "observer");
    assert!(player(&wait_frame(&o, |_| true), "p1").is_null());
}

#[test]
fn a_zone_line_moves_the_player_on_its_own() {
    let host = zone_host();
    host.create("zone", "west", &json!({ "edge": 5, "next": "east" }))
        .unwrap();
    host.create("zone", "east", &json!({})).unwrap();
    let q = subscribe(&host, "west", "p2");
    input(&host, "west", "p2", json!("join")).unwrap();
    input(&host, "west", "p2", json!({ "move": { "dx": 6 } })).unwrap();
    let notice = wait_frame(&q, |v| v.get("transfer").is_some());
    assert_eq!(notice["transfer"]["shard"], "east");
    let o = subscribe(&host, "east", "observer");
    assert_eq!(
        player(&wait_frame(&o, |s| !s["players"]["p2"].is_null()), "p2")["x"],
        6
    );
}

#[test]
fn a_transfer_needs_a_player_and_a_target() {
    let host = zone_host();
    host.create("zone", "a", &json!({})).unwrap();
    host.create("zone", "b", &json!({})).unwrap();
    let err = host.transfer("a", "nobody", "b", Value::Null).unwrap_err();
    assert_eq!(err.code(), "SHARD_TRANSFER_NO_PLAYER");
    let _q = subscribe(&host, "a", "p1");
    input(&host, "a", "p1", json!("join")).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        host.transfer("a", "p1", "gone", Value::Null)
            .unwrap_err()
            .code(),
        "SHARD_NOT_FOUND"
    );
    assert_eq!(
        host.transfer("gone", "p1", "b", Value::Null)
            .unwrap_err()
            .code(),
        "SHARD_NOT_FOUND"
    );
    assert_eq!(
        host.transfer("a", "p1", "a", Value::Null)
            .unwrap_err()
            .code(),
        "SHARD_TRANSFER_REFUSED"
    );
}

/// The transfer protocol against the directory in Postgres, on one machine:
/// each step saves the shards' states with the transfer row, and a row left
/// `out` for 15 s (as a source that crashed after step 1 leaves it; the
/// row is written directly here) is finished by the source's machine.
#[test]
fn transfers_on_a_cluster_save_both_shards_and_finish_a_row_left_open() {
    let _serial = DIRECTORY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    use pylon_runtime::shard_cluster::{MachineConfig, ShardDirectory, Transfer};
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: PYLON_TEST_PG_URL not set");
        return;
    };
    let pool = pylon_storage::pg_datastore::PgPool::connect(&url, 4, Duration::from_secs(5))
        .expect("test Postgres pool");
    let check = ShardDirectory::open_pg(Arc::clone(&pool)).unwrap();
    let host = zone_host();
    let run = format!("{:x}", rand::random::<u32>());
    let machine = format!("tm-{run}");
    host.attach_cluster(
        ShardDirectory::open_pg(pool).unwrap(),
        MachineConfig {
            id: machine.clone(),
            address: None,
            capacity: 10,
            fly_instance: None,
        },
    );
    let (z1, z2, z3) = (
        format!("z1-{run}"),
        format!("z2-{run}"),
        format!("z3-{run}"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while host
        .create_on("zone", &z1, &json!({}), Some(&machine))
        .is_err()
    {
        assert!(Instant::now() < deadline, "no lease");
        std::thread::sleep(Duration::from_millis(100));
    }
    host.create_on("zone", &z2, &json!({}), Some(&machine))
        .unwrap();
    host.create_on("zone", &z3, &json!({ "closed": true }), Some(&machine))
        .unwrap();
    let saved = |shard: &str| -> Value {
        let p = check.placement(shard).unwrap().unwrap();
        let bytes = check
            .load_owned_state(shard, &p.machine_id, p.epoch)
            .unwrap()
            .flatten()
            .unwrap_or_else(|| b"{}".to_vec());
        serde_json::from_slice(&bytes).unwrap()
    };

    let q = subscribe(&host, &z1, "p1");
    input(&host, &z1, "p1", json!("join")).unwrap();
    input(&host, &z1, "p1", json!({ "hit": { "damage": 5 } })).unwrap();
    wait_frame(&q, |s| s["players"]["p1"]["hp"] == 95);

    // Moved: the source's saved state lost the player, the target's has it,
    // and the row says `in`.
    host.transfer(&z1, "p1", &z2, Value::Null).unwrap();
    assert!(saved(&z1)["p1"].is_null());
    assert_eq!(saved(&z2)["p1"]["hp"], 95);
    let rows = check.transfers_of("p1").unwrap();
    let moved = rows.last().unwrap().clone();
    assert_eq!(
        (moved.status.as_str(), moved.to_shard.as_str()),
        ("in", z2.as_str())
    );

    // A second delivery of the same row (a retried call) changes nothing:
    // the player, hurt in z2 since (hp 92), is not replaced by the row's
    // state (hp 95).
    let q2 = subscribe(&host, &z2, "p1");
    input(&host, &z2, "p1", json!({ "hit": { "damage": 3 } })).unwrap();
    wait_frame(&q2, |s| s["players"]["p1"]["hp"] == 92);
    use pylon_runtime::shard_cluster::{RemoteOp, RemoteReply};
    assert!(matches!(
        host.run_remote(RemoteOp::TransferIn {
            id: moved.id.clone()
        }),
        RemoteReply::Ok(_)
    ));
    let after = dyn_shard(&host, &z2).tick_number() + 1;
    assert_eq!(
        wait_frame_from(&q2, after, |_| true)["players"]["p1"]["hp"],
        92
    );

    // Refused: the player stays, in the source's saved state too.
    assert_eq!(
        host.transfer(&z2, "p1", &z3, Value::Null)
            .unwrap_err()
            .code(),
        "SHARD_TRANSFER_REFUSED"
    );
    assert_eq!(saved(&z2)["p1"]["hp"], 92);
    assert!(saved(&z3)["p1"].is_null());
    let refused = check.transfers_of("p1").unwrap().last().unwrap().clone();
    assert_eq!(
        (refused.status.as_str(), refused.to_shard.as_str()),
        ("back", z3.as_str())
    );
    // Delivering a row the source took back is refused, and adds nothing.
    assert!(matches!(
        host.run_remote(RemoteOp::TransferIn {
            id: refused.id.clone()
        }),
        RemoteReply::Err { .. }
    ));
    assert!(saved(&z3)["p1"].is_null());

    // A row as a source that crashed right after step 1 leaves it.
    let p = check.placement(&z1).unwrap().unwrap();
    let orphaned = Transfer {
        id: format!("t-{run}"),
        subscriber: "p9".into(),
        from_shard: z1.clone(),
        to_shard: z2.clone(),
        state: serde_json::to_vec(
            &json!({ "x": 4, "hp": 40, "buffs": [], "cooldowns": { "dash": 90000 } }),
        )
        .unwrap(),
        auth: json!({}),
        status: "out".into(),
    };
    assert!(check
        .begin_transfer(&orphaned, &machine, p.epoch, None)
        .unwrap());
    let deadline = Instant::now() + Duration::from_secs(40);
    while saved(&z2)["p9"].is_null() {
        assert!(
            Instant::now() < deadline,
            "the unfinished transfer was not finished"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(saved(&z2)["p9"]["hp"], 40);
    assert_eq!(check.transfer(&orphaned.id).unwrap().unwrap().status, "in");

    for id in [&z1, &z2, &z3] {
        host.stop(id);
    }
    host.stop_all();
}

#[test]
fn a_closed_zone_takes_its_own_player_back() {
    // Both zones keep newcomers out. A move between them is refused, and the
    // source must still take its own player back (`returning`).
    let host = zone_host();
    host.create("zone", "keep", &json!({ "closed": true }))
        .unwrap();
    host.create("zone", "vault", &json!({ "closed": true }))
        .unwrap();
    let q = subscribe(&host, "keep", "p1");
    input(&host, "keep", "p1", json!("join")).unwrap();
    input(&host, "keep", "p1", json!({ "hit": { "damage": 7 } })).unwrap();
    wait_frame(&q, |s| s["players"]["p1"]["hp"] == 93);

    let err = host
        .transfer("keep", "p1", "vault", Value::Null)
        .unwrap_err();
    assert_eq!(err.code(), "SHARD_TRANSFER_REFUSED", "{err}");
    let after = dyn_shard(&host, "keep").tick_number() + 1;
    let snap = wait_frame_from(&q, after, |_| true);
    assert_eq!(snap["players"]["p1"]["hp"], 93);
}

#[test]
fn a_player_arriving_keeps_an_empty_target_from_stopping_as_idle() {
    let kind = WasmShardKind::compile(
        "zone",
        &guest_wasm("zone"),
        config(SnapshotFormat::Json),
        WasmLimits {
            idle_shutdown: Duration::from_secs(3),
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let host = WasmShardHost::new(vec![kind]);
    host.create("zone", "src", &json!({})).unwrap();
    host.create("zone", "dst", &json!({})).unwrap();
    let started = Instant::now();
    let _q = subscribe(&host, "src", "p1");
    input(&host, "src", "p1", json!("join")).unwrap();
    // dst has had no subscriber since it started.
    std::thread::sleep(Duration::from_millis(2600));
    host.transfer("src", "p1", "dst", Value::Null).unwrap();
    // Past dst's limit counted from its start, within it counted from the
    // arrival: the client has its full idle limit to connect.
    std::thread::sleep(Duration::from_millis(6500).saturating_sub(started.elapsed()));
    assert!(
        host.info("dst").is_some_and(|i| i.running),
        "the target stopped as idle with the player just in it"
    );
}

/// A source that crashed after step 1 is started on another machine from
/// saved state, which finishes its move at once (not after 15 s).
#[test]
fn a_move_left_open_by_a_crash_is_finished_when_the_source_starts_elsewhere() {
    let _serial = DIRECTORY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    use pylon_runtime::shard_cluster::{MachineConfig, ShardDirectory, Transfer};
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: PYLON_TEST_PG_URL not set");
        return;
    };
    let pool = pylon_storage::pg_datastore::PgPool::connect(&url, 6, Duration::from_secs(5))
        .expect("test Postgres pool");
    let check = ShardDirectory::open_pg(Arc::clone(&pool)).unwrap();
    let run = format!("{:x}", rand::random::<u32>());
    let (m1, m2) = (format!("m1-{run}"), format!("m2-{run}"));
    let (h1, h2) = (zone_host(), zone_host());
    for (host, id) in [(&h1, &m1), (&h2, &m2)] {
        host.attach_cluster(
            ShardDirectory::open_pg(Arc::clone(&pool)).unwrap(),
            MachineConfig {
                id: id.clone(),
                address: None,
                capacity: 10,
                fly_instance: None,
            },
        );
    }
    let (src, dst) = (format!("src-{run}"), format!("dst-{run}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while h1.create_on("zone", &src, &json!({}), Some(&m1)).is_err()
        || h2.create_on("zone", &dst, &json!({}), Some(&m2)).is_err()
    {
        assert!(Instant::now() < deadline, "no lease");
        std::thread::sleep(Duration::from_millis(100));
    }
    // m1 removed p9 from src and wrote the row, then went away.
    let p = check.placement(&src).unwrap().unwrap();
    let open = Transfer {
        id: format!("t-{run}"),
        subscriber: "p9".into(),
        from_shard: src.clone(),
        to_shard: dst.clone(),
        state: serde_json::to_vec(&json!({ "x": 1, "hp": 12, "buffs": [], "cooldowns": {} }))
            .unwrap(),
        auth: json!({}),
        status: "out".into(),
    };
    assert!(check
        .begin_transfer(&open, &m1, p.epoch, Some(b"{}"))
        .unwrap());
    // p8 moved src -> dst earlier, before m1 went away.
    let done = Transfer {
        id: format!("d-{run}"),
        subscriber: "p8".into(),
        ..open.clone()
    };
    assert!(check.begin_transfer(&done, &m1, p.epoch, None).unwrap());
    let dst_epoch = check.placement(&dst).unwrap().unwrap().epoch;
    assert_eq!(
        check
            .accept_transfer(&done.id, &dst, &m2, dst_epoch, None)
            .unwrap(),
        pylon_runtime::shard_cluster::Settle::Done
    );
    let written = Instant::now();
    h1.stop_all();

    // m2 starts src and, in the same breath, finishes the move.
    let deadline = written + Duration::from_secs(10);
    loop {
        let status = check.transfer(&open.id).unwrap().unwrap().status;
        if status == "in" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the move was not finished (still {status}); src placed {:?}; h2 runs {:?}",
            check.placement(&src).unwrap(),
            h2.list()
                .iter()
                .map(|i| (&i.id, i.running))
                .collect::<Vec<_>>(),
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(check.placement(&src).unwrap().unwrap().machine_id, m2);
    // p8's connection comes back to src, now on m2: it still learns where
    // p8 went.
    let back = subscribe(&h2, &src, "p8");
    let notice = wait_frame(&back, |v| v.get("transfer").is_some());
    assert_eq!(notice["transfer"]["shard"], dst.as_str());
    h2.stop(&src);
    h2.stop(&dst);
    h2.stop_all();
}

// -- Messages between shards --------------------------------------------------

/// The last snapshot on `q` whose `heard` list satisfies `ok`, within 5 s.
fn wait_heard(q: &pylon_realtime::OutboundQueue, ok: impl Fn(&[String]) -> bool) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "not heard within 5 s");
        let Some(f) = q.pop_blocking(Duration::from_millis(100)) else {
            continue;
        };
        if f.kind != FrameKind::Snapshot {
            continue;
        }
        let snap: Value = serde_json::from_slice(&f.bytes).unwrap();
        let heard: Vec<String> = serde_json::from_value(snap["heard"].clone()).unwrap_or_default();
        if ok(&heard) {
            return heard;
        }
    }
}

/// Snapshots on `q` for `for_ms`; true when any heard satisfies `ok`.
fn heard_within(
    q: &pylon_realtime::OutboundQueue,
    for_ms: u64,
    ok: impl Fn(&[String]) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_millis(for_ms);
    while Instant::now() < deadline {
        if let Some(f) = q.pop_blocking(Duration::from_millis(50)) {
            if f.kind == FrameKind::Snapshot {
                let snap: Value = serde_json::from_slice(&f.bytes).unwrap();
                let heard: Vec<String> =
                    serde_json::from_value(snap["heard"].clone()).unwrap_or_default();
                if ok(&heard) {
                    return true;
                }
            }
        }
    }
    false
}

#[test]
fn messages_reach_one_shard_a_group_or_all() {
    let host = zone_host();
    host.create("zone", "n1", &json!({ "group": "north" }))
        .unwrap();
    host.create("zone", "n2", &json!({ "group": "north" }))
        .unwrap();
    host.create("zone", "s1", &json!({ "group": "south" }))
        .unwrap();
    let qn1 = subscribe(&host, "n1", "watch");
    let qn2 = subscribe(&host, "n2", "watch");
    let qs1 = subscribe(&host, "s1", "watch");
    // A tick after start: the groups are known.
    wait_heard(&qn1, |_| true);
    wait_heard(&qs1, |_| true);
    let _p = subscribe(&host, "n1", "p1");
    input(&host, "n1", "p1", json!("join")).unwrap();

    // To a group: the other north zone hears; south does not.
    input(
        &host,
        "n1",
        "p1",
        json!({ "shout": { "text": "rally", "to": "group:north" } }),
    )
    .unwrap();
    wait_heard(&qn2, |h| h.iter().any(|m| m == "n1> p1: rally"));
    assert!(!heard_within(&qs1, 400, |h| h
        .iter()
        .any(|m| m.contains("rally"))));

    // To all: everyone but the sender.
    input(
        &host,
        "n1",
        "p1",
        json!({ "shout": { "text": "relic taken" } }),
    )
    .unwrap();
    wait_heard(&qs1, |h| h.iter().any(|m| m == "n1> p1: relic taken"));
    wait_heard(&qn2, |h| h.iter().any(|m| m == "n1> p1: relic taken"));
    assert!(!heard_within(&qn1, 400, |h| h
        .iter()
        .any(|m| m.contains("relic"))));

    // To one shard.
    input(
        &host,
        "n1",
        "p1",
        json!({ "shout": { "text": "psst", "to": "shard:s1" } }),
    )
    .unwrap();
    wait_heard(&qs1, |h| h.iter().any(|m| m == "n1> p1: psst"));
    assert!(!heard_within(&qn2, 400, |h| h
        .iter()
        .any(|m| m.contains("psst"))));

    // From a server function: no sender; the data is JSON.
    host.publish("all", "shout", br#""server restart in 5""#)
        .unwrap();
    wait_heard(&qn1, |h| {
        h.iter().any(|m| m == r#"> "server restart in 5""#)
    });
    assert_eq!(
        host.publish("north", "shout", b"x").unwrap_err().code(),
        "SHARD_MESSAGE_INVALID"
    );
    assert!(host.publish("all", "", b"x").is_err());
}

/// A cluster bus that delivers each envelope to every other subscriber in
/// this process.
struct LoopbackBus {
    id: String,
    hub: Arc<std::sync::Mutex<Vec<(String, pylon_cluster::SubscriberHandler)>>>,
}

impl pylon_cluster::ClusterBus for LoopbackBus {
    fn publish(&self, envelope: &pylon_cluster::Envelope) {
        let handlers: Vec<_> = self.hub.lock().unwrap().iter().cloned().collect();
        for (_, handler) in handlers {
            handler(envelope.clone());
        }
    }
    fn subscribe(&self, handler: pylon_cluster::SubscriberHandler) {
        self.hub.lock().unwrap().push((self.id.clone(), handler));
    }
    fn instance_id(&self) -> &str {
        &self.id
    }
}

#[test]
fn messages_cross_machines_on_the_cluster_bus() {
    let hub = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (h1, h2) = (zone_host(), zone_host());
    for (host, id) in [(&h1, "m1"), (&h2, "m2")] {
        host.attach_bus(Arc::new(LoopbackBus {
            id: id.into(),
            hub: Arc::clone(&hub),
        }));
    }
    h1.create("zone", "west", &json!({})).unwrap();
    h2.create("zone", "east", &json!({ "group": "realm" }))
        .unwrap();
    let q = subscribe(&h2, "east", "watch");
    wait_heard(&q, |_| true);
    let _p = subscribe(&h1, "west", "p1");
    input(&h1, "west", "p1", json!("join")).unwrap();
    input(&h1, "west", "p1", json!({ "shout": { "text": "to all" } })).unwrap();
    wait_heard(&q, |h| h.iter().any(|m| m == "west> p1: to all"));
    // Exactly once: the bus does not echo it back or deliver it twice.
    assert!(!heard_within(&q, 400, |h| {
        h.iter().filter(|m| *m == "west> p1: to all").count() > 1
    }));
    // Groups are per machine: the bus carries the message, and the machine
    // that runs a member delivers it.
    input(
        &h1,
        "west",
        "p1",
        json!({ "shout": { "text": "realm", "to": "group:realm" } }),
    )
    .unwrap();
    wait_heard(&q, |h| h.iter().any(|m| m == "west> p1: realm"));
    input(
        &h1,
        "west",
        "p1",
        json!({ "shout": { "text": "direct", "to": "shard:east" } }),
    )
    .unwrap();
    wait_heard(&q, |h| h.iter().any(|m| m == "west> p1: direct"));
}

/// Read one HTTP request, check its cluster signature for machine `me`,
/// answer, and return the body (None when the signature does not verify).
fn read_signed_op(mut conn: std::net::TcpStream, me: &str) -> Option<String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut reader = BufReader::new(conn.try_clone().ok()?);
    let (mut length, mut auth) = (0usize, String::new());
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().ok()?,
                "x-pylon-cluster-auth" => auth = value.trim().to_string(),
                _ => {}
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let ok = pylon_runtime::shard_cluster::verify(me, &auth, &body).is_ok();
    let reply = r#"{"ok":1}"#;
    let _ = write!(
        conn,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
    ok.then(|| String::from_utf8_lossy(&body).into_owned())
}

/// On a cluster without a bus: a machine that cannot be reached does not
/// hold up delivery on this one, and a message another machine sends
/// (the signed Deliver call) reaches the shard it names.
#[test]
fn a_dead_machine_does_not_hold_up_messages_and_deliver_reaches_a_shard() {
    use pylon_runtime::shard_cluster::{MachineConfig, RemoteOp, RemoteReply, ShardDirectory};
    let _serial = DIRECTORY_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
        eprintln!("skipping: PYLON_TEST_PG_URL not set");
        return;
    };
    let pool = pylon_storage::pg_datastore::PgPool::connect(&url, 4, Duration::from_secs(5))
        .expect("test Postgres pool");
    let run = format!("{:x}", rand::random::<u32>());
    let machine = format!("mm-{run}");
    let host = zone_host();
    host.attach_cluster(
        ShardDirectory::open_pg(Arc::clone(&pool)).unwrap(),
        MachineConfig {
            id: machine.clone(),
            address: None,
            capacity: 10,
            fly_instance: None,
        },
    );
    // Machines that look live: one that cannot be reached, one that takes
    // the connection and never answers, and one that answers.
    let stalled = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stalled_addr = format!("http://{}", stalled.local_addr().unwrap());
    let held: Arc<std::sync::Mutex<Vec<std::net::TcpStream>>> = Arc::default();
    {
        let held = Arc::clone(&held);
        std::thread::spawn(move || {
            for conn in stalled.incoming().flatten() {
                held.lock().unwrap().push(conn);
            }
        });
    }
    let healthy_id = format!("ok-{run}");
    let healthy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let healthy_addr = format!("http://{}", healthy.local_addr().unwrap());
    let delivered: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    {
        let (delivered, me) = (Arc::clone(&delivered), healthy_id.clone());
        std::thread::spawn(move || {
            for conn in healthy.incoming().flatten() {
                if let Some(body) = read_signed_op(conn, &me) {
                    delivered.lock().unwrap().push(body);
                }
            }
        });
    }
    let fakes = [
        (format!("dead-{run}"), "http://10.255.255.1:9".to_string()),
        (format!("stalled-{run}"), stalled_addr),
        (healthy_id.clone(), healthy_addr),
    ];
    // They look live for a minute: gone when this test ends (a panic too),
    // or a later test's shard could be homed on a machine that never runs
    // it.
    struct Forget(Arc<pylon_storage::pg_datastore::PgPool>, Vec<String>);
    impl Drop for Forget {
        fn drop(&mut self) {
            let _ = self.0.with_client_once(|c| {
                c.execute(
                    "DELETE FROM _pylon_shard_machines WHERE machine_id = ANY($1)",
                    &[&self.1],
                )
            });
        }
    }
    let _forget = Forget(
        Arc::clone(&pool),
        fakes.iter().map(|(id, _)| id.clone()).collect(),
    );
    for (id, address) in fakes {
        pool.with_client_once(|c| {
            c.execute(
                "INSERT INTO _pylon_shard_machines (machine_id, address, capacity, heartbeat_at, epoch)
                 VALUES ($1, $2, 10,
                         (extract(epoch from clock_timestamp()) * 1000)::bigint + 60000, 1)",
                &[&id, &address],
            )
        })
        .unwrap();
    }
    let (a, b) = (format!("ma-{run}"), format!("mb-{run}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while host
        .create_on("zone", &a, &json!({}), Some(&machine))
        .is_err()
    {
        assert!(Instant::now() < deadline, "no lease");
        std::thread::sleep(Duration::from_millis(100));
    }
    host.create_on("zone", &b, &json!({}), Some(&machine))
        .unwrap();
    let q = subscribe(&host, &b, "watch");
    wait_heard(&q, |_| true);

    // 200 messages to all: every one is for the dead machine too.
    let started = Instant::now();
    for i in 0..200 {
        host.publish("all", "shout", format!("\"n{i}\"").as_bytes())
            .unwrap();
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "publishing waited on the dead machine: {:?}",
        started.elapsed()
    );
    wait_heard(&q, |h| h.iter().any(|m| m == r#"> "n199""#));
    // The machine that answers gets them, signed, while the stalled one
    // still holds its first request.
    let deadline = Instant::now() + Duration::from_secs(10);
    let last = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, r#""n199""#);
    while !delivered.lock().unwrap().iter().any(|b| b.contains(&last)) {
        assert!(
            Instant::now() < deadline,
            "the healthy machine got no messages"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !held.lock().unwrap().is_empty(),
        "the stalled machine got no request"
    );

    // Another machine's Deliver call.
    let reply = host.run_remote(RemoteOp::Deliver {
        from: "elsewhere".into(),
        to: format!("shard:{b}"),
        topic: "shout".into(),
        data_b64: base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            "hello from afar",
        ),
    });
    assert!(
        matches!(reply, RemoteReply::Ok(ref n) if n == &json!(1)),
        "{reply:?}"
    );
    wait_heard(&q, |h| h.iter().any(|m| m == "elsewhere> hello from afar"));

    host.stop(&a);
    host.stop(&b);
    host.stop_all();
    pool.with_client_once(|c| {
        c.execute(
            "DELETE FROM _pylon_shard_machines WHERE machine_id = $1",
            &[&format!("dead-{run}")],
        )
    })
    .unwrap();
}

/// The end hook reports a stop someone asked for and an idle stop, once
/// each, with the shard's kind.
#[test]
fn the_end_hook_reports_stopped_and_idle_shards() {
    use pylon_runtime::shard_wasm::ShardEnded;
    let kind = WasmShardKind::compile(
        "zone",
        &guest_wasm("zone"),
        config(SnapshotFormat::Json),
        WasmLimits {
            idle_shutdown: Duration::from_secs(1),
            ..WasmLimits::default()
        },
    )
    .unwrap();
    let host = WasmShardHost::new(vec![kind]);
    let seen: Arc<std::sync::Mutex<Vec<ShardEnded>>> = Arc::default();
    let sink = Arc::clone(&seen);
    host.on_shard_end(Box::new(move |e| sink.lock().unwrap().push(e.clone())));
    host.create("zone", "asked", &json!({})).unwrap();
    host.create("zone", "empty", &json!({})).unwrap();

    assert!(host.stop("asked"));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [ShardEnded {
            id: "asked".into(),
            kind: "zone".into(),
            reason: "stopped"
        }]
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while seen.lock().unwrap().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    // Let a few more sweeps run: nothing is reported twice.
    std::thread::sleep(Duration::from_millis(2500));
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.as_slice(),
        [
            ShardEnded {
                id: "asked".into(),
                kind: "zone".into(),
                reason: "stopped"
            },
            ShardEnded {
                id: "empty".into(),
                kind: "zone".into(),
                reason: "idle"
            }
        ]
    );
}

/// Shutting the host down is not an end: the hook hears nothing.
#[test]
fn shutdown_does_not_report_shards_as_ended() {
    let host = WasmShardHost::new(vec![WasmShardKind::compile(
        "zone",
        &guest_wasm("zone"),
        config(SnapshotFormat::Json),
        WasmLimits::default(),
    )
    .unwrap()]);
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    host.on_shard_end(Box::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    host.create("zone", "a", &json!({})).unwrap();
    host.create("zone", "b", &json!({})).unwrap();
    host.stop_all();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
}
