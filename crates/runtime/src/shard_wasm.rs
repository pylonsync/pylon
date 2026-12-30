//! Shards whose simulation is a WebAssembly module the app ships.
//!
//! An app declares shard kinds in `app.ts` (`shards: [shard({ name, wasm })]`)
//! and builds each module with the `pylon-shard-guest` crate, or with any
//! toolchain that implements its ABI (see that crate's docs). The stock
//! `pylon` binary compiles the modules at boot. `ctx.shards.create` in a
//! function starts one instance per shard id.
//!
//! Each shard owns one module instance. The instance runs on the shard's
//! tick thread through [`WasmSim`], an ordinary [`SimState`], so the tick
//! loop, input limits, outbound queues, and transports are the same as for
//! a shard written in Rust.
//!
//! Limits:
//! - Each tick (its inputs, `tick`, and the snapshots) has one time budget,
//!   and so does each authorize call and init. The budget counts the CPU
//!   time the module's calls use: not the host's work between calls, and
//!   not time the thread waits for a CPU (a busy or throttled machine). A
//!   module that runs past it traps, and the shard stops.
//! - Each instance has a memory cap. A module that grows past it traps.
//! - A module may import only `pylon.log`. It gets no clock, randomness,
//!   files, or network, so the same inputs replay to the same state.
//!   NaN bit patterns are canonicalized, so floats agree across CPUs.
//! - A trap stops the shard and is logged with the module's last error line
//!   (its panic message).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use pylon_realtime::{
    EntityId, EntityPos, InterestArea, InterestConfig, LagCompensation, Plane, RawInput,
    RawSnapshot, Replicated, ReplicatedRef, ReplicationConfig, Rewind, Shard, ShardAuth,
    ShardConfig, ShardRegistry, SimState, SnapshotFormat, SubscriberId, Visibility,
};
use serde::{Deserialize, Serialize};

use crate::shard_cluster::{
    self, choose, home, Claim, Machine, MachineConfig, Placement, RemoteOp, RemoteReply,
    ShardDirectory,
};

mod data;
mod drain;
mod messages;
mod transfer;
pub use messages::{check_send, MessageError, Outbox, SendError, Target};

/// True when a shard call that failed with `code` is made again (see
/// `data::retryable`).
pub fn retryable_code(code: &str) -> bool {
    data::retryable(code)
}
pub use transfer::{TransferError, Transferred};
use wasmtime::{
    Caller, Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
    TypedFunc, UpdateDeadline,
};

/// The guest ABI version this host speaks.
pub const ABI_VERSION: i32 = 1;

/// How often the engine's epoch advances: how often a running call checks
/// its deadline.
const EPOCH_TICK: Duration = Duration::from_millis(2);

/// Native stack a guest call may use.
const MAX_WASM_STACK: usize = 128 << 10;

/// Longest guest log line kept, in bytes.
const MAX_LOG_LINE: usize = 2048;

/// Bytes of one client input or shard message.
const MAX_INPUT: usize = 64 * 1024;

const STATUS_OK: i32 = 0;
const STATUS_ERR: i32 = 1;
const STATUS_SAME_AS_BROADCAST: i32 = 2;
/// `pylon_save`: the shard keeps no saved state.
const STATUS_NONE: i32 = 3;

/// The process-wide engine, and the thread that advances its epoch.
fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut config = Config::new();
        config.epoch_interruption(true);
        config.cranelift_nan_canonicalization(true);
        config.relaxed_simd_deterministic(true);
        config.wasm_multi_memory(false);
        config.wasm_memory64(false);
        // Guest calls run on threads with 512 KiB stacks (HTTP workers call
        // the authorize hooks). Keep the guest's share well under that, so a
        // deep recursion traps instead of overflowing the native stack.
        config.max_wasm_stack(MAX_WASM_STACK);
        let engine = Engine::new(&config).expect("wasmtime engine config is valid");
        let ticker = engine.weak();
        std::thread::Builder::new()
            .name("pylon-wasm-epoch".into())
            .spawn(move || {
                while let Some(engine) = ticker.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    std::thread::sleep(EPOCH_TICK);
                }
            })
            .expect("spawn the wasm epoch thread");
        engine
    })
}

// ---------------------------------------------------------------------------
// Kinds: one compiled module per declared shard kind
// ---------------------------------------------------------------------------

/// Limits for one shard kind's instances.
#[derive(Debug, Clone)]
pub struct WasmLimits {
    /// Linear memory cap per instance.
    pub memory_bytes: usize,
    /// CPU time budget for the module's calls in one tick (its inputs,
    /// `tick`, and the snapshots), or in one authorize call or init. Past
    /// it the module traps.
    pub budget: Duration,
    /// Instances of this kind that may run at once.
    pub max_instances: usize,
    /// Log lines one instance may write per second (burst: 4x).
    pub log_lines_per_sec: f64,
    /// Stop a shard that has had no subscribers for this long. Zero never
    /// stops it.
    pub idle_shutdown: Duration,
    /// Entities the host's copy of a replicating module's store may hold.
    /// The module's memory cap does not cover that copy.
    pub max_replicated_entities: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 64 << 20,
            budget: Duration::from_millis(100),
            max_instances: 64,
            log_lines_per_sec: 20.0,
            idle_shutdown: Duration::from_secs(90),
            max_replicated_entities: 100_000,
        }
    }
}

/// A shard kind: a compiled module plus the config its shards run with.
pub struct WasmShardKind {
    name: String,
    module: Module,
    linker: Linker<HostState>,
    config: ShardConfig,
    limits: WasmLimits,
    /// The machine's lease, when the host runs in a cluster: set once, and
    /// shared by every instance started afterwards.
    lease: OnceLock<Arc<LeaseClock>>,
}

/// When this machine's lease on the shard directory ends, shared by the
/// stores of the shards it runs. A guest call is refused once it has
/// passed, and a call running at that moment is interrupted, so a shard
/// never runs past the lease even if the fence thread is late.
#[derive(Default)]
pub struct LeaseClock {
    /// Milliseconds after [`LeaseClock::base`]; 0 means no lease.
    until_ms: AtomicU64,
}

impl LeaseClock {
    fn base() -> Instant {
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    fn millis(at: Instant) -> u64 {
        at.saturating_duration_since(Self::base()).as_millis() as u64
    }

    /// `at` rounded down to the clock's millisecond: the lease stores its
    /// end this way, so it and the guests' clock expire at the same instant.
    fn floor(at: Instant) -> Instant {
        Self::base() + Duration::from_millis(Self::millis(at))
    }

    /// The lease now ends at `until`, or has ended when None.
    pub fn set(&self, until: Option<Instant>) {
        let ms = until.map_or(0, |u| Self::millis(u).max(1));
        self.until_ms.store(ms, Ordering::Release);
    }

    pub fn expired(&self) -> bool {
        Self::millis(Instant::now()) >= self.until_ms.load(Ordering::Acquire)
    }
}

const REQUIRED_EXPORTS: &[&str] = &[
    "memory",
    "pylon_shard_abi",
    "pylon_scratch",
    "pylon_output_ptr",
    "pylon_output_len",
    "pylon_init",
    "pylon_apply_input",
    "pylon_tick",
    "pylon_snapshot",
    "pylon_snapshot_for",
    "pylon_is_finished",
    "pylon_authorize_subscribe",
    "pylon_authorize_input",
];

/// The largest `pylon_calls` or `pylon_writes` output the host reads.
const MAX_DATA_OUTPUT: usize = 8 * 1024 * 1024;

/// Saved-state exports: both or neither (see pylon-shard-guest).
const SAVE_EXPORTS: &[&str] = &["pylon_save", "pylon_restore"];
/// Optional: lag compensation. Both or neither.
const LAG_EXPORTS: &[&str] = &["pylon_lag_compensation", "pylon_apply_input_at"];
/// What a module may import (see pylon-shard-guest's ABI docs).
const ALLOWED_IMPORTS: &[&str] = &["log", "view_position", "view_near"];
/// Optional: messages between shards. Both or neither.
const MESSAGE_EXPORTS: &[&str] = &["pylon_outbox", "pylon_on_message"];
/// Optional: calling the app's functions. Both or neither.
const CALL_EXPORTS: &[&str] = &["pylon_calls", "pylon_call_result"];
/// Optional: moving players between shards. All or none.
const TRANSFER_EXPORTS: &[&str] = &[
    "pylon_transfer_out",
    "pylon_transfer_in",
    "pylon_transfer_requests",
];

/// Interest management exports: all or none (see pylon-shard-guest).
const INTEREST_EXPORTS: &[&str] = &[
    "pylon_interest",
    "pylon_entities",
    "pylon_interest_area",
    "pylon_filter_visible",
    "pylon_snapshot_visible",
];

impl WasmShardKind {
    /// Compile and check a module. Fails on a codec other than JSON or
    /// MessagePack, an import the host does not provide, or a missing
    /// export.
    pub fn compile(
        name: &str,
        wasm: &[u8],
        config: ShardConfig,
        limits: WasmLimits,
    ) -> Result<Self, String> {
        codec_id(config.snapshot_format)?;
        let engine = engine();
        let module = Module::from_binary(engine, wasm)
            .map_err(|e| format!("shard \"{name}\": invalid WebAssembly module: {e:#}"))?;
        for import in module.imports() {
            if import.module() != "pylon" || !ALLOWED_IMPORTS.contains(&import.name()) {
                return Err(format!(
                    "shard \"{name}\": the module imports {}.{}; a shard module may import only pylon.log, \
                     pylon.view_position, and pylon.view_near (build for wasm32-unknown-unknown, not WASI)",
                    import.module(),
                    import.name()
                ));
            }
        }
        let exported: Vec<&str> = module.exports().map(|e| e.name()).collect();
        let missing: Vec<&str> = REQUIRED_EXPORTS
            .iter()
            .copied()
            .filter(|n| !exported.contains(n))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "shard \"{name}\": the module is missing exports {}; build it with pylon-shard-guest's export_shard!",
                missing.join(", ")
            ));
        }
        for group in [
            INTEREST_EXPORTS,
            LAG_EXPORTS,
            SAVE_EXPORTS,
            TRANSFER_EXPORTS,
            MESSAGE_EXPORTS,
            CALL_EXPORTS,
        ] {
            let present: Vec<&str> = group
                .iter()
                .copied()
                .filter(|n| exported.contains(n))
                .collect();
            if !present.is_empty() && present.len() != group.len() {
                return Err(format!(
                    "shard \"{name}\": the module exports {} but not all of {}",
                    present.join(", "),
                    group.join(", ")
                ));
            }
        }
        let mut linker = Linker::new(engine);
        linker
            .func_wrap("pylon", "log", guest_log)
            .and_then(|l| l.func_wrap("pylon", "view_position", guest_view_position))
            .and_then(|l| l.func_wrap("pylon", "view_near", guest_view_near))
            .map_err(|e| format!("shard \"{name}\": {e:#}"))?;
        Ok(Self {
            name: name.to_string(),
            module,
            linker,
            config,
            limits,
            lease: OnceLock::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Bind instances started from now on to a machine's lease. Set once
    /// (the cluster host does it when it joins the directory); later calls
    /// do nothing.
    pub fn set_lease_clock(&self, clock: Arc<LeaseClock>) {
        let _ = self.lease.set(clock);
    }

    pub fn config(&self) -> &ShardConfig {
        &self.config
    }

    pub fn limits(&self) -> &WasmLimits {
        &self.limits
    }

    /// True when the module can save and restore its state.
    pub fn saves_state(&self) -> bool {
        self.module.exports().any(|e| e.name() == "pylon_save")
    }

    /// True when the module sends or receives messages between shards.
    pub fn messages(&self) -> bool {
        self.module.exports().any(|e| e.name() == "pylon_outbox")
    }

    /// True when the module calls the app's functions.
    pub fn calls(&self) -> bool {
        self.module.exports().any(|e| e.name() == "pylon_calls")
    }

    /// True when the module writes entity fields.
    pub fn writes(&self) -> bool {
        self.module.exports().any(|e| e.name() == "pylon_writes")
    }

    /// True when the module can move players to and from other shards.
    pub fn transfers(&self) -> bool {
        self.module
            .exports()
            .any(|e| e.name() == "pylon_transfer_out")
    }

    /// Instantiate the module and run `pylon_init` with `params`.
    pub fn instantiate(
        &self,
        shard_id: &str,
        params: &serde_json::Value,
    ) -> Result<WasmSim, String> {
        self.start(shard_id, params, None)
    }

    /// Instantiate the module and rebuild the shard from `state`, bytes an
    /// earlier instance's [`WasmSim::save`] returned.
    pub fn restore(
        &self,
        shard_id: &str,
        params: &serde_json::Value,
        state: &[u8],
    ) -> Result<WasmSim, String> {
        if !self.saves_state() {
            return Err(format!(
                "shard kind \"{}\" does not save state (its module has no pylon_restore)",
                self.name
            ));
        }
        self.start(shard_id, params, Some(state))
    }

    fn start(
        &self,
        shard_id: &str,
        params: &serde_json::Value,
        state: Option<&[u8]>,
    ) -> Result<WasmSim, String> {
        let codec = codec_id(self.config.snapshot_format)?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(self.limits.memory_bytes)
            .memories(1)
            .instances(1)
            .tables(4)
            .table_elements(100_000)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(
            engine(),
            HostState {
                limits,
                shard_id: shard_id.to_string(),
                log_budget: LogBudget::new(self.limits.log_lines_per_sec),
                last_error_line: None,
                budget: self.limits.budget,
                spent: Duration::ZERO,
                // The start function runs inside `instantiate`.
                call_started: Some(thread_cpu_time()),
                lease: self.lease.get().cloned(),
                rewind: None,
            },
        );
        store.limiter(|s| &mut s.limits);
        // The epoch thread only wakes the check. The budget itself is the
        // thread's CPU time: on a loaded machine the epoch thread's 2 ms
        // sleeps run long, and a budget counted in epoch ticks would stretch
        // with them; wall time would count time the tick thread waits for a
        // CPU, which is not the module's.
        store.epoch_deadline_callback(|ctx| {
            Ok(
                if ctx.data().used() >= ctx.data().budget || ctx.data().lease_lapsed() {
                    UpdateDeadline::Interrupt
                } else {
                    UpdateDeadline::Continue(1)
                },
            )
        });
        store.set_epoch_deadline(1);

        let instance = self
            .linker
            .instantiate(&mut store, &self.module)
            .map_err(|e| {
                // A start function interrupted because the lease ended is
                // not the module's failure.
                if store.data().lease_lapsed() {
                    LEASE_LAPSED.to_string()
                } else {
                    describe_error(&store, &e, self.limits.budget)
                }
            })?;
        // The start function is done; the host's setup below is not the
        // module's time.
        let data = store.data_mut();
        data.spent = data.used();
        data.call_started = None;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or("the module's `memory` export is not a memory")?;
        macro_rules! func {
            ($name:literal) => {
                instance
                    .get_typed_func(&mut store, $name)
                    .map_err(|e| format!("export {} has the wrong signature: {e:#}", $name))?
            };
        }
        let abi: TypedFunc<(), i32> = func!("pylon_shard_abi");
        let exports = Exports {
            scratch: func!("pylon_scratch"),
            output_ptr: func!("pylon_output_ptr"),
            output_len: func!("pylon_output_len"),
            init: func!("pylon_init"),
            apply_input: func!("pylon_apply_input"),
            tick: func!("pylon_tick"),
            snapshot: func!("pylon_snapshot"),
            snapshot_for: func!("pylon_snapshot_for"),
            is_finished: func!("pylon_is_finished"),
            authorize_subscribe: func!("pylon_authorize_subscribe"),
            authorize_input: func!("pylon_authorize_input"),
            replication: if instance
                .get_export(&mut store, "pylon_replication")
                .is_some()
            {
                Some(func!("pylon_replication"))
            } else {
                None
            },
            save: if instance.get_export(&mut store, "pylon_save").is_some() {
                Some(SaveExports {
                    save: func!("pylon_save"),
                    restore: func!("pylon_restore"),
                })
            } else {
                None
            },
            messages: if instance.get_export(&mut store, "pylon_outbox").is_some() {
                Some(MessageExports {
                    outbox: func!("pylon_outbox"),
                    on_message: func!("pylon_on_message"),
                })
            } else {
                None
            },
            calls: if instance.get_export(&mut store, "pylon_calls").is_some() {
                Some(CallExports {
                    calls: func!("pylon_calls"),
                    result: func!("pylon_call_result"),
                })
            } else {
                None
            },
            writes: if instance.get_export(&mut store, "pylon_writes").is_some() {
                Some(func!("pylon_writes"))
            } else {
                None
            },
            transfer: if instance
                .get_export(&mut store, "pylon_transfer_out")
                .is_some()
            {
                Some(TransferExports {
                    out: func!("pylon_transfer_out"),
                    accept: func!("pylon_transfer_in"),
                    requests: func!("pylon_transfer_requests"),
                })
            } else {
                None
            },
            lag: if instance
                .get_export(&mut store, "pylon_lag_compensation")
                .is_some()
            {
                Some(LagExports {
                    config: func!("pylon_lag_compensation"),
                    apply_at: func!("pylon_apply_input_at"),
                })
            } else {
                None
            },
            interest: if instance.get_export(&mut store, "pylon_interest").is_some() {
                Some(InterestExports {
                    config: func!("pylon_interest"),
                    entities: func!("pylon_entities"),
                    area: func!("pylon_interest_area"),
                    filter: func!("pylon_filter_visible"),
                    snapshot: func!("pylon_snapshot_visible"),
                })
            } else {
                None
            },
        };
        let mut inner = Inner {
            store,
            memory,
            exports,
            budget: self.limits.budget,
            in_tick: false,
            format: self.config.snapshot_format,
            broadcast: None,
            last_good: None,
            failed: Failure::default(),
            interest_shared: false,
        };

        let version = inner.call(&abi, ())?;
        if version != ABI_VERSION {
            return Err(format!(
                "the module speaks shard ABI {version}; this pylon speaks {ABI_VERSION}"
            ));
        }
        let init = serde_json::to_vec(&serde_json::json!({ "shard": shard_id, "params": params }))
            .map_err(|e| e.to_string())?;
        let (status, export) = match (state, inner.exports.save.clone()) {
            (None, _) => {
                let init_fn = inner.exports.init.clone();
                let (ptr, len) = inner.write_args(&[&init])?[0];
                (inner.call(&init_fn, (codec, ptr, len))?, "pylon_init")
            }
            (Some(state), Some(save)) => {
                let args = inner.write_args(&[&init, state])?;
                let ((ip, il), (sp, sl)) = (args[0], args[1]);
                (
                    inner.call(&save.restore, (codec, ip, il, sp, sl))?,
                    "pylon_restore",
                )
            }
            (Some(_), None) => return Err("the module has no pylon_restore".into()),
        };
        match status {
            STATUS_OK => {}
            STATUS_ERR => return Err(format!("{export} refused: {}", inner.output_text()?)),
            other => return Err(format!("{export} returned status {other}")),
        }
        // Lag compensation is read once, now the state exists.
        let lag = match inner.exports.lag.clone() {
            None => None,
            Some(l) => match inner.call(&l.config, ())? {
                0 => None,
                1 => {
                    let out = inner.output_at_most(8)?;
                    let word = |i: usize| {
                        out.get(i..i + 4)
                            .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
                    };
                    match (word(0), word(4)) {
                        (Some(history_ticks), Some(max_view_delay_ms)) => Some(LagCompensation {
                            history_ticks,
                            max_view_delay_ms,
                        }),
                        _ => return Err("pylon_lag_compensation wrote fewer than 8 bytes".into()),
                    }
                }
                other => return Err(format!("pylon_lag_compensation returned {other}")),
            },
        };
        Ok(WasmSim {
            inner: RefCell::new(inner),
            mirror: RefCell::new(Replicated::new()),
            replication: std::cell::Cell::new(None),
            lag,
            limits: self.limits.clone(),
        })
    }
}

fn codec_id(format: SnapshotFormat) -> Result<i32, String> {
    match format {
        SnapshotFormat::Json | SnapshotFormat::JsonCompact => Ok(0),
        SnapshotFormat::MessagePack => Ok(1),
        SnapshotFormat::Bincode => {
            Err("a WebAssembly shard uses the json or msgpack codec, not bincode".into())
        }
    }
}

// ---------------------------------------------------------------------------
// Host state and the log import
// ---------------------------------------------------------------------------

struct HostState {
    limits: StoreLimits,
    shard_id: String,
    log_budget: LogBudget,
    /// The last error-level line the module logged. The guest SDK logs a
    /// panic's message just before it traps.
    last_error_line: Option<String>,
    /// The current operation's CPU time budget.
    budget: Duration,
    /// CPU time the operation's finished calls used.
    spent: Duration,
    /// The thread's CPU time when the running call started; None between
    /// calls. The host's work between calls does not count.
    call_started: Option<Duration>,
    /// The machine's lease in a cluster.
    lease: Option<Arc<LeaseClock>>,
    /// What the subscriber drew, during `pylon_apply_input_at`; the
    /// `view_*` imports answer from it.
    rewind: Option<Rewind>,
}

impl HostState {
    /// CPU time the operation has used, including the running call.
    fn used(&self) -> Duration {
        self.spent
            + self
                .call_started
                .map_or(Duration::ZERO, |s| thread_cpu_time().saturating_sub(s))
    }

    fn lease_lapsed(&self) -> bool {
        self.lease.as_ref().is_some_and(|l| l.expired())
    }
}

struct LogBudget {
    rate: f64,
    tokens: f64,
    last: Instant,
    dropped: u64,
}

impl LogBudget {
    fn new(rate: f64) -> Self {
        Self {
            rate,
            tokens: rate * 4.0,
            last: Instant::now(),
            dropped: 0,
        }
    }

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let refill = now.duration_since(self.last).as_secs_f64() * self.rate;
        self.tokens = (self.tokens + refill).min(self.rate * 4.0);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            self.dropped += 1;
            false
        }
    }
}

/// `pylon.view_position(id, out_ptr) -> found`: where the subscriber drew
/// entity `id` at its view tick, as three f64 at `out_ptr`.
fn guest_view_position(mut caller: Caller<'_, HostState>, id: i64, out: i32) -> i32 {
    let Some(pos) = caller
        .data()
        .rewind
        .as_ref()
        .and_then(|r| r.position_at(id as u64))
    else {
        return 0;
    };
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return 0;
    };
    let mut bytes = [0u8; 24];
    for (i, v) in pos.iter().enumerate() {
        bytes[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    match memory.write(&mut caller, out as u32 as usize, &bytes) {
        Ok(()) => 1,
        Err(_) => 0,
    }
}

/// `pylon.view_near(x, y, z, radius, out_ptr, cap) -> count`: the entities
/// the subscriber drew within `radius` of the point at its view tick; up to
/// `cap` of them at `out_ptr`, 32 bytes each (id, x, y, z).
fn guest_view_near(
    mut caller: Caller<'_, HostState>,
    x: f64,
    y: f64,
    z: f64,
    radius: f64,
    out: i32,
    cap: i32,
) -> i32 {
    let near = match caller.data().rewind.as_ref() {
        Some(r) if radius.is_finite() && radius >= 0.0 => r.entities_near([x, y, z], radius),
        _ => return 0,
    };
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return 0;
    };
    let take = near.len().min(cap.max(0) as usize);
    let mut bytes = Vec::with_capacity(take * 32);
    for (id, p) in &near[..take] {
        bytes.extend_from_slice(&id.to_le_bytes());
        for v in p {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    if memory
        .write(&mut caller, out as u32 as usize, &bytes)
        .is_err()
    {
        return -1;
    }
    near.len().min(i32::MAX as usize) as i32
}

fn guest_log(mut caller: Caller<'_, HostState>, level: i32, ptr: i32, len: i32) {
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return;
    };
    let len = (len.max(0) as usize).min(MAX_LOG_LINE);
    let mut buf = vec![0u8; len];
    if memory.read(&caller, ptr as u32 as usize, &mut buf).is_err() {
        return;
    }
    let line = String::from_utf8_lossy(&buf).into_owned();
    let state = caller.data_mut();
    if level >= 3 {
        state.last_error_line = Some(line.clone());
    }
    if !state.log_budget.take() {
        return;
    }
    let dropped = std::mem::take(&mut state.log_budget.dropped);
    let shard = &state.shard_id;
    if dropped > 0 {
        tracing::warn!("[shard {shard}] dropped {dropped} log lines over the rate limit");
    }
    match level {
        0 => tracing::debug!("[shard {shard}] {line}"),
        1 => tracing::info!("[shard {shard}] {line}"),
        2 => tracing::warn!("[shard {shard}] {line}"),
        _ => tracing::error!("[shard {shard}] {line}"),
    }
}

/// The calling thread's CPU time: time it ran, not time it waited.
#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec, and the clock id is a
    // constant the platform defines.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if rc != 0 {
        return Duration::ZERO;
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// The calling thread's CPU time: time it ran, not time it waited.
#[cfg(windows)]
fn thread_cpu_time() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: GetCurrentThread returns a pseudo-handle valid on this
    // thread, and every pointer is to a local FILETIME.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Duration::ZERO;
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // FILETIME counts 100 ns intervals.
    Duration::from_nanos((ticks(kernel) + ticks(user)).saturating_mul(100))
}

const LEASE_LAPSED: &str = "this machine's lease on the shard directory lapsed";

fn describe_error(store: &Store<HostState>, err: &wasmtime::Error, budget: Duration) -> String {
    let base = match err.downcast_ref::<Trap>() {
        Some(Trap::Interrupt) => format!("the module ran past its {budget:?} CPU time budget"),
        Some(trap) => format!("the module trapped: {trap}"),
        // The top-level message is "error while executing at wasm
        // backtrace"; the cause (a memory limit, a host error) is at the root.
        None => format!("the module trapped: {}", err.root_cause()),
    };
    tracing::debug!("[shard {}] {err:?}", store.data().shard_id);
    match &store.data().last_error_line {
        Some(line) => format!("{base} ({line})"),
        None => base,
    }
}

// ---------------------------------------------------------------------------
// WasmSim: SimState over one module instance
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Exports {
    scratch: TypedFunc<i32, i32>,
    output_ptr: TypedFunc<(), i32>,
    output_len: TypedFunc<(), i32>,
    init: TypedFunc<(i32, i32, i32), i32>,
    apply_input: TypedFunc<(i32, i32, i32, i32), i32>,
    tick: TypedFunc<i64, ()>,
    snapshot: TypedFunc<(), i32>,
    snapshot_for: TypedFunc<(i32, i32), i32>,
    is_finished: TypedFunc<(), i32>,
    authorize_subscribe: TypedFunc<(i32, i32, i32, i32), i32>,
    authorize_input: TypedFunc<(i32, i32, i32, i32, i32, i32), i32>,
    interest: Option<InterestExports>,
    replication: Option<TypedFunc<(), i32>>,
    save: Option<SaveExports>,
    transfer: Option<TransferExports>,
    messages: Option<MessageExports>,
    calls: Option<CallExports>,
    writes: Option<TypedFunc<(), i32>>,
    lag: Option<LagExports>,
}

#[derive(Clone)]
struct LagExports {
    config: TypedFunc<(), i32>,
    apply_at: TypedFunc<(i32, i32, i32, i32, f64, f64), i32>,
}

#[derive(Clone)]
struct CallExports {
    calls: TypedFunc<(), i32>,
    result: TypedFunc<(i32, i32, i32, i32, i32), i32>,
}

#[derive(Clone)]
struct MessageExports {
    outbox: TypedFunc<(), i32>,
    on_message: TypedFunc<(i32, i32, i32, i32, i32, i32), i32>,
}

#[derive(Clone)]
struct TransferExports {
    out: TypedFunc<(i32, i32), i32>,
    accept: TypedFunc<(i32, i32, i32, i32, i32, i32, i32), i32>,
    requests: TypedFunc<(), i32>,
}

#[derive(Clone)]
struct SaveExports {
    save: TypedFunc<(), i32>,
    restore: TypedFunc<(i32, i32, i32, i32, i32), i32>,
}

#[derive(Clone)]
struct InterestExports {
    config: TypedFunc<(), i32>,
    entities: TypedFunc<(), i32>,
    area: TypedFunc<(i32, i32), i32>,
    filter: TypedFunc<(i32, i32, i32, i32), i32>,
    snapshot: TypedFunc<(i32, i32, i32, i32), i32>,
}

struct Inner {
    store: Store<HostState>,
    memory: Memory,
    exports: Exports,
    budget: Duration,
    /// True from the first call of a tick (an input or `tick`) through
    /// `is_finished`, which the shard calls last. The whole tick shares one
    /// deadline.
    in_tick: bool,
    format: SnapshotFormat,
    /// This tick's broadcast snapshot, shared by every subscriber the module
    /// sends the broadcast to. Cleared by an input or a tick.
    broadcast: Option<RawSnapshot>,
    /// The last snapshot the module produced, sent in place of a snapshot
    /// the module failed to produce.
    last_good: Option<RawSnapshot>,
    /// Why the module stopped. Once set, no call reaches the module again.
    failed: Failure,
    /// The module's last answer: its snapshot depends only on the visible set.
    interest_shared: bool,
}

/// Why a module stopped, shared between its run and the host.
#[derive(Clone, Default)]
pub(crate) struct Failure(Arc<Mutex<Option<String>>>);

impl Failure {
    pub(crate) fn get(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }

    /// Record why the module stopped; the first reason stays.
    pub(crate) fn set(&self, why: &str) {
        self.0
            .lock()
            .unwrap()
            .get_or_insert_with(|| why.to_string());
    }
}

impl Inner {
    fn call<P: wasmtime::WasmParams, R: wasmtime::WasmResults>(
        &mut self,
        f: &TypedFunc<P, R>,
        params: P,
    ) -> Result<R, String> {
        if let Some(why) = self.failed.get() {
            return Err(format!("shard stopped: {why}"));
        }
        if self.store.data().lease_lapsed() {
            let why = LEASE_LAPSED.to_string();
            self.failed.set(&why);
            return Err(why);
        }
        self.store.data_mut().call_started = Some(thread_cpu_time());
        let result = f.call(&mut self.store, params);
        let data = self.store.data_mut();
        data.spent = data.used();
        data.call_started = None;
        result.map_err(|e| {
            let why = if self.store.data().lease_lapsed() {
                LEASE_LAPSED.to_string()
            } else {
                describe_error(&self.store, &e, self.budget)
            };
            tracing::error!("[shard {}] stopped: {why}", self.store.data().shard_id);
            self.failed.set(&why);
            why
        })
    }

    /// Start a time budget. Every call until the next `begin_op` shares it.
    fn begin_op(&mut self) {
        self.store.data_mut().spent = Duration::ZERO;
        self.store.set_epoch_deadline(1);
    }

    /// Start the tick's budget at its first call.
    fn enter_tick(&mut self) {
        if !self.in_tick {
            self.in_tick = true;
            self.begin_op();
        }
    }

    /// Copy call arguments into the module's scratch buffer. Returns each
    /// argument's (pointer, length).
    fn write_args(&mut self, args: &[&[u8]]) -> Result<Vec<(i32, i32)>, String> {
        let total: usize = args.iter().map(|a| a.len()).sum();
        let total = i32::try_from(total).map_err(|_| "call arguments over 2 GiB".to_string())?;
        let scratch = self.exports.scratch.clone();
        let base = self.call(&scratch, total)? as u32 as usize;
        let mut out = Vec::with_capacity(args.len());
        let mut offset = base;
        for arg in args {
            self.memory
                .write(&mut self.store, offset, arg)
                .map_err(|_| self.fail("pylon_scratch returned a buffer outside memory"))?;
            out.push((offset as i32, arg.len() as i32));
            offset += arg.len();
        }
        Ok(out)
    }

    fn output(&mut self) -> Result<Vec<u8>, String> {
        self.output_at_most(usize::MAX)
    }

    /// The output buffer, when it holds at most `max` bytes.
    fn output_at_most(&mut self, max: usize) -> Result<Vec<u8>, String> {
        let (ptr_fn, len_fn) = (
            self.exports.output_ptr.clone(),
            self.exports.output_len.clone(),
        );
        let ptr = self.call(&ptr_fn, ())? as u32 as usize;
        let len = self.call(&len_fn, ())?;
        let len = usize::try_from(len).map_err(|_| self.fail("pylon_output_len is negative"))?;
        if len > max {
            return Err(self.fail(&format!("the output is {len} bytes (at most {max})")));
        }
        // Bounds-check against the module's memory before copying, so a bad
        // length cannot make the host allocate past the memory cap.
        let bytes = ptr
            .checked_add(len)
            .and_then(|end| self.memory.data(&self.store).get(ptr..end))
            .map(<[u8]>::to_vec);
        bytes.ok_or_else(|| self.fail("the output buffer is outside memory"))
    }

    fn output_text(&mut self) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.output()?).into_owned())
    }

    /// Stop the module for a broken ABI contract.
    fn fail(&mut self, why: &str) -> String {
        tracing::error!("[shard {}] stopped: {why}", self.store.data().shard_id);
        self.failed.set(why);
        why.to_string()
    }

    /// Map a status that carries a message in the output.
    fn status(&mut self, status: i32, export: &str) -> Result<(), String> {
        match status {
            STATUS_OK => Ok(()),
            STATUS_ERR => Err(self.output_text()?),
            other => Err(self.fail(&format!("{export} returned status {other}"))),
        }
    }

    fn broadcast(&mut self) -> Result<RawSnapshot, String> {
        if let Some(snap) = &self.broadcast {
            return Ok(snap.clone());
        }
        let f = self.exports.snapshot.clone();
        let status = self.call(&f, ())?;
        match status {
            STATUS_OK => {}
            STATUS_ERR => {
                let why = format!("pylon_snapshot failed: {}", self.output_text()?);
                return Err(self.fail(&why));
            }
            other => return Err(self.fail(&format!("pylon_snapshot returned status {other}"))),
        }
        let snap = RawSnapshot::new(self.format, self.output()?);
        self.broadcast = Some(snap.clone());
        self.last_good = Some(snap.clone());
        Ok(snap)
    }

    fn snapshot_for(&mut self, sid: &str) -> Result<RawSnapshot, String> {
        let f = self.exports.snapshot_for.clone();
        let (sp, sl) = self.write_args(&[sid.as_bytes()])?[0];
        match self.call(&f, (sp, sl))? {
            STATUS_OK => Ok(RawSnapshot::new(self.format, self.output()?)),
            STATUS_SAME_AS_BROADCAST => self.broadcast(),
            STATUS_ERR => {
                let why = format!("pylon_snapshot_for failed: {}", self.output_text()?);
                Err(self.fail(&why))
            }
            other => Err(self.fail(&format!("pylon_snapshot_for returned status {other}"))),
        }
    }

    /// What every subscriber gets when the module could not produce the
    /// broadcast snapshot: the last broadcast it did produce, which every
    /// subscriber was allowed to see.
    fn fallback_snapshot(&self) -> RawSnapshot {
        self.last_good
            .clone()
            .unwrap_or_else(|| self.null_snapshot())
    }

    /// What one subscriber gets when the module could not produce that
    /// subscriber's snapshot. Never a broadcast: a per-subscriber snapshot
    /// may exist to hide entities the broadcast holds.
    fn null_snapshot(&self) -> RawSnapshot {
        let null: &[u8] = match self.format {
            SnapshotFormat::MessagePack => &[0xc0],
            _ => b"null",
        };
        RawSnapshot::new(self.format, null)
    }
}

/// A [`SimState`] backed by one instance of a shard module.
pub struct WasmSim {
    // SimState takes `&self` for snapshots and authorization, and a wasm
    // call needs `&mut Store`. The shard holds its state behind a mutex, so
    // one call runs at a time and the RefCell never sees a second borrow.
    inner: RefCell<Inner>,
    /// The host's copy of the module's replicated store, rebuilt from the
    /// change logs `pylon_replication` returns. Its own cell, so the shard
    /// can hold a borrow of it while calling the module for interest.
    mirror: RefCell<Replicated>,
    /// The module's last replication settings; None when it does not
    /// replicate.
    replication: std::cell::Cell<Option<ReplicationConfig>>,
    /// The module's lag compensation, read when it started.
    lag: Option<LagCompensation>,
    limits: WasmLimits,
}

impl WasmSim {
    /// Why the module stopped, if it did.
    pub fn failure(&self) -> Option<String> {
        self.inner.borrow().failed.get()
    }

    /// The cell holding why the module stopped: readable without the
    /// shard's state lock, which a tick or a move can hold while it waits
    /// on the database.
    pub(crate) fn failure_cell(&self) -> Failure {
        self.inner.borrow().failed.clone()
    }

    /// The state to start the shard again from ([`WasmShardKind::restore`]),
    /// or `None` when the module keeps none. Call it between ticks (the
    /// shard's state lock held): it has its own time budget. An error means
    /// the module trapped or broke the ABI, and the shard has stopped.
    pub fn save(&self) -> Result<Option<Vec<u8>>, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(save) = inner.exports.save.clone() else {
            return Ok(None);
        };
        inner.begin_op();
        match inner.call(&save.save, ())? {
            STATUS_OK => inner.output().map(Some),
            STATUS_NONE => Ok(None),
            STATUS_ERR => Err(format!("pylon_save refused: {}", inner.output_text()?)),
            other => Err(inner.fail(&format!("pylon_save returned status {other}"))),
        }
    }

    fn transfer_exports(inner: &Inner) -> Result<TransferExports, String> {
        inner
            .exports
            .transfer
            .clone()
            .ok_or_else(|| "this shard's module does not transfer players".to_string())
    }

    /// Take `subscriber`'s entity out of the shard (see the guest SDK's
    /// `Shard::transfer_out`). `Ok(None)`: the subscriber has no entity.
    /// Call it with the state lock held, outside a tick.
    pub fn transfer_out(&self, subscriber: &str) -> Result<Option<Vec<u8>>, String> {
        let mut inner = self.inner.borrow_mut();
        let t = Self::transfer_exports(&inner)?;
        inner.begin_op();
        let args = inner.write_args(&[subscriber.as_bytes()])?;
        let (sp, sl) = args[0];
        match inner.call(&t.out, (sp, sl))? {
            STATUS_OK => inner.output().map(Some),
            STATUS_NONE => Ok(None),
            STATUS_ERR => Err(format!(
                "pylon_transfer_out refused: {}",
                inner.output_text()?
            )),
            other => Err(inner.fail(&format!("pylon_transfer_out returned status {other}"))),
        }
    }

    /// Give `subscriber`'s entity to the shard from `state` a
    /// `transfer_out` returned; `returning` when it is the shard's own player
    /// coming back from a failed move. `Err` is a refusal (or a stopped
    /// module). Call it with the state lock held, outside a tick.
    pub fn transfer_in(
        &self,
        subscriber: &str,
        state: &[u8],
        auth: &ShardAuth,
        returning: bool,
    ) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        let t = Self::transfer_exports(&inner)?;
        inner.begin_op();
        let auth = auth_json(auth);
        let args = inner.write_args(&[subscriber.as_bytes(), state, &auth])?;
        let ((sp, sl), (tp, tl), (ap, al)) = (args[0], args[1], args[2]);
        match inner.call(&t.accept, (sp, sl, tp, tl, ap, al, i32::from(returning)))? {
            STATUS_OK => Ok(()),
            STATUS_ERR => Err(format!(
                "pylon_transfer_in refused: {}",
                inner.output_text()?
            )),
            other => Err(inner.fail(&format!("pylon_transfer_in returned status {other}"))),
        }
    }

    /// What the module sends after a tick, and its groups when they
    /// changed. Called from the tick hook, inside the tick's time budget.
    pub(crate) fn outbox(&self) -> Result<Option<messages::Outbox>, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(m) = inner.exports.messages.clone() else {
            return Ok(None);
        };
        if !inner.in_tick {
            inner.begin_op();
        }
        match inner.call(&m.outbox, ())? {
            STATUS_OK => {
                let bytes = inner.output_at_most(messages::MAX_OUTBOX_BYTES)?;
                messages::Outbox::parse(&bytes)
                    .map(Some)
                    .map_err(|e| inner.fail(&format!("pylon_outbox sent a bad outbox: {e}")))
            }
            STATUS_NONE => Ok(None),
            STATUS_ERR => Err(format!("pylon_outbox refused: {}", inner.output_text()?)),
            other => Err(inner.fail(&format!("pylon_outbox returned status {other}"))),
        }
    }

    /// The function calls the module asks for. Called from the tick hook,
    /// inside the tick's time budget.
    pub(crate) fn calls(&self) -> Result<Vec<data::Call>, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(c) = inner.exports.calls.clone() else {
            return Ok(Vec::new());
        };
        if !inner.in_tick {
            inner.begin_op();
        }
        match inner.call(&c.calls, ())? {
            STATUS_OK => {
                let bytes = inner.output_at_most(MAX_DATA_OUTPUT)?;
                serde_json::from_slice(&bytes)
                    .map_err(|e| inner.fail(&format!("pylon_calls sent bad JSON: {e}")))
            }
            STATUS_NONE => Ok(Vec::new()),
            STATUS_ERR => Err(format!("pylon_calls refused: {}", inner.output_text()?)),
            other => Err(inner.fail(&format!("pylon_calls returned status {other}"))),
        }
    }

    /// The entity fields the module asks to write. Called from the tick
    /// hook, inside the tick's time budget.
    pub(crate) fn writes(&self) -> Result<Vec<data::Write>, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(f) = inner.exports.writes.clone() else {
            return Ok(Vec::new());
        };
        if !inner.in_tick {
            inner.begin_op();
        }
        match inner.call(&f, ())? {
            STATUS_OK => {
                let bytes = inner.output_at_most(MAX_DATA_OUTPUT)?;
                serde_json::from_slice(&bytes)
                    .map_err(|e| inner.fail(&format!("pylon_writes sent bad JSON: {e}")))
            }
            STATUS_NONE => Ok(Vec::new()),
            STATUS_ERR => Err(format!("pylon_writes refused: {}", inner.output_text()?)),
            other => Err(inner.fail(&format!("pylon_writes returned status {other}"))),
        }
    }

    /// The players the module wants moved, as (subscriber, target shard).
    /// Called from the tick hook, inside the tick's time budget.
    pub fn transfer_requests(&self) -> Result<Vec<(String, String)>, String> {
        let mut inner = self.inner.borrow_mut();
        let Some(t) = inner.exports.transfer.clone() else {
            return Ok(Vec::new());
        };
        if !inner.in_tick {
            inner.begin_op();
        }
        match inner.call(&t.requests, ())? {
            STATUS_OK => {
                let bytes = inner.output()?;
                serde_json::from_slice(&bytes)
                    .map_err(|e| inner.fail(&format!("pylon_transfer_requests sent bad JSON: {e}")))
            }
            STATUS_NONE => Ok(Vec::new()),
            STATUS_ERR => Err(format!(
                "pylon_transfer_requests refused: {}",
                inner.output_text()?
            )),
            other => Err(inner.fail(&format!("pylon_transfer_requests returned status {other}"))),
        }
    }
}

/// The auth context in the JSON shape the guest SDK's `Auth` reads.
fn auth_json(auth: &ShardAuth) -> Vec<u8> {
    #[derive(Serialize)]
    struct Wire<'a> {
        user_id: &'a Option<String>,
        is_admin: bool,
        roles: &'a [String],
        tenant_id: &'a Option<String>,
        ticket: &'a Option<pylon_realtime::ShardTicket>,
    }
    serde_json::to_vec(&Wire {
        user_id: &auth.user_id,
        is_admin: auth.is_admin,
        roles: &auth.roles,
        tenant_id: &auth.tenant_id,
        ticket: &auth.ticket,
    })
    .unwrap_or_else(|_| b"{}".to_vec())
}

/// Refuse an input that is too large to copy into the module: a module that
/// runs out of memory stops its shard.
fn check_input_size(input: &RawInput) -> Result<(), String> {
    let len = input.bytes().len();
    if len > MAX_INPUT {
        return Err(format!(
            "the input has {len} bytes; the limit is {MAX_INPUT}"
        ));
    }
    Ok(())
}

impl SimState for WasmSim {
    type Input = RawInput;
    type Snapshot = RawSnapshot;
    type Error = String;

    fn apply_input(
        &mut self,
        subscriber_id: &SubscriberId,
        input: RawInput,
        _now: Instant,
    ) -> Result<(), String> {
        check_input_size(&input)?;
        let inner = self.inner.get_mut();
        inner.enter_tick();
        inner.broadcast = None;
        let f = inner.exports.apply_input.clone();
        let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), input.bytes()])?;
        let status = inner.call(&f, (args[0].0, args[0].1, args[1].0, args[1].1))?;
        inner.status(status, "pylon_apply_input")
    }

    fn tick_time(&self) -> Option<pylon_realtime::TickTime> {
        let inner = self.inner.borrow();
        let state = inner.store.data();
        Some(pylon_realtime::TickTime {
            // The previous operation's time does not count for the tick.
            used: if inner.in_tick {
                state.spent
            } else {
                Duration::ZERO
            },
            budget: state.budget,
        })
    }

    fn on_message(&mut self, message: &pylon_realtime::ShardMessage) {
        let inner = self.inner.get_mut();
        let Some(m) = inner.exports.messages.clone() else {
            return;
        };
        inner.enter_tick();
        let Ok(args) = inner.write_args(&[
            message.from.as_bytes(),
            message.topic.as_bytes(),
            &message.data,
        ]) else {
            return;
        };
        let ((fp, fl), (tp, tl), (dp, dl)) = (args[0], args[1], args[2]);
        if let Ok(status) = inner.call(&m.on_message, (fp, fl, tp, tl, dp, dl)) {
            if status == STATUS_ERR {
                let why = inner.output_text().unwrap_or_default();
                tracing::warn!(
                    "[shard {}] pylon_on_message refused: {why}",
                    inner.store.data().shard_id
                );
            }
        }
    }

    fn on_call_result(&mut self, result: &pylon_realtime::CallResult) {
        let inner = self.inner.get_mut();
        let Some(c) = inner.exports.calls.clone() else {
            return;
        };
        inner.enter_tick();
        let Ok(args) = inner.write_args(&[result.key.as_bytes(), &result.data]) else {
            return;
        };
        let ((kp, kl), (dp, dl)) = (args[0], args[1]);
        if let Ok(status) = inner.call(&c.result, (kp, kl, i32::from(result.ok), dp, dl)) {
            if status == STATUS_ERR {
                let why = inner.output_text().unwrap_or_default();
                tracing::warn!(
                    "[shard {}] pylon_call_result refused: {why}",
                    inner.store.data().shard_id
                );
            }
        }
    }

    fn tick(&mut self, dt: Duration) {
        let inner = self.inner.get_mut();
        inner.enter_tick();
        inner.broadcast = None;
        let f = inner.exports.tick.clone();
        let nanos = i64::try_from(dt.as_nanos()).unwrap_or(i64::MAX);
        let _ = inner.call(&f, nanos);
    }

    fn snapshot(&self) -> RawSnapshot {
        let mut inner = self.inner.borrow_mut();
        if !inner.in_tick {
            inner.begin_op();
        }
        inner
            .broadcast()
            .unwrap_or_else(|_| inner.fallback_snapshot())
    }

    fn snapshot_for(&self, subscriber_id: &SubscriberId) -> RawSnapshot {
        let mut inner = self.inner.borrow_mut();
        if !inner.in_tick {
            inner.begin_op();
        }
        inner
            .snapshot_for(subscriber_id.as_str())
            .unwrap_or_else(|_| inner.null_snapshot())
    }

    fn is_finished(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        // The shard calls this last in a tick: the next call starts a new
        // budget.
        let in_tick = std::mem::take(&mut inner.in_tick);
        if inner.failed.get().is_some() {
            return true;
        }
        if !in_tick {
            inner.begin_op();
        }
        let f = inner.exports.is_finished.clone();
        match inner.call(&f, ()) {
            Ok(v) => v != 0,
            Err(_) => true,
        }
    }

    fn authorize_subscribe(
        &self,
        subscriber_id: &SubscriberId,
        auth: &ShardAuth,
    ) -> Result<(), String> {
        let mut inner = self.inner.borrow_mut();
        inner.begin_op();
        let f = inner.exports.authorize_subscribe.clone();
        let auth = auth_json(auth);
        let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), &auth])?;
        let status = inner.call(&f, (args[0].0, args[0].1, args[1].0, args[1].1))?;
        inner.status(status, "pylon_authorize_subscribe")
    }

    fn authorize_input(
        &self,
        subscriber_id: &SubscriberId,
        auth: &ShardAuth,
        input: &RawInput,
    ) -> Result<(), String> {
        check_input_size(input)?;
        let mut inner = self.inner.borrow_mut();
        inner.begin_op();
        let f = inner.exports.authorize_input.clone();
        let auth = auth_json(auth);
        let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), &auth, input.bytes()])?;
        let status = inner.call(
            &f,
            (
                args[0].0, args[0].1, args[1].0, args[1].1, args[2].0, args[2].1,
            ),
        )?;
        inner.status(status, "pylon_authorize_input")
    }

    fn interest_config(&self) -> Option<InterestConfig> {
        let mut inner = self.inner.borrow_mut();
        let f = inner.exports.interest.as_ref()?.config.clone();
        if !inner.in_tick {
            inner.begin_op();
        }
        match inner.call(&f, ()).ok()? {
            0 => None,
            1 => {
                let out = inner.output().ok()?;
                if out.len() != 12 {
                    inner.fail("pylon_interest output is not 12 bytes");
                    return None;
                }
                inner.interest_shared = u32::from_le_bytes(out[8..12].try_into().unwrap()) & 1 == 1;
                Some(InterestConfig {
                    cell_size: f32::from_le_bytes(out[0..4].try_into().unwrap()),
                    margin: f32::from_le_bytes(out[4..8].try_into().unwrap()),
                })
            }
            other => {
                inner.fail(&format!("pylon_interest returned {other}"));
                None
            }
        }
    }

    fn entities(&self, out: &mut Vec<EntityPos>) {
        let mut inner = self.inner.borrow_mut();
        let Some(f) = inner.exports.interest.as_ref().map(|i| i.entities.clone()) else {
            return;
        };
        let Ok(status) = inner.call(&f, ()) else {
            return;
        };
        if inner.status(status, "pylon_entities").is_err() {
            return;
        }
        let Ok(bytes) = inner.output() else { return };
        if bytes.len() % 16 != 0 {
            inner.fail("pylon_entities output is not a whole number of 16-byte entries");
            return;
        }
        out.extend(bytes.chunks_exact(16).map(|c| EntityPos {
            id: u64::from_le_bytes(c[0..8].try_into().unwrap()),
            x: f32::from_le_bytes(c[8..12].try_into().unwrap()),
            y: f32::from_le_bytes(c[12..16].try_into().unwrap()),
        }));
    }

    fn interest_area(&self, subscriber_id: &SubscriberId) -> Option<InterestArea> {
        let mut inner = self.inner.borrow_mut();
        let f = inner.exports.interest.as_ref()?.area.clone();
        let (sp, sl) = inner
            .write_args(&[subscriber_id.as_str().as_bytes()])
            .ok()?[0];
        match inner.call(&f, (sp, sl)).ok()? {
            0 => None,
            1 => {
                let out = inner.output().ok()?;
                if out.len() != 12 {
                    inner.fail("pylon_interest_area output is not 12 bytes");
                    return None;
                }
                let f32_at = |i: usize| f32::from_le_bytes(out[i..i + 4].try_into().unwrap());
                Some(InterestArea {
                    x: f32_at(0),
                    y: f32_at(4),
                    radius: f32_at(8),
                })
            }
            other => {
                inner.fail(&format!("pylon_interest_area returned {other}"));
                None
            }
        }
    }

    fn filter_visible(&self, subscriber_id: &SubscriberId, ids: &mut Vec<EntityId>) {
        let mut inner = self.inner.borrow_mut();
        let Some(f) = inner.exports.interest.as_ref().map(|i| i.filter.clone()) else {
            return;
        };
        let packed: Vec<u8> = ids.iter().flat_map(|id| id.to_le_bytes()).collect();
        // A module that fails here stops the shard; show the subscriber
        // nothing rather than everything.
        let filtered = (|| -> Result<Vec<EntityId>, String> {
            let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), &packed])?;
            let status = inner.call(&f, (args[0].0, args[0].1, args[1].0, args[1].1))?;
            inner.status(status, "pylon_filter_visible")?;
            let out = inner.output()?;
            if out.len() % 8 != 0 {
                return Err(inner.fail("pylon_filter_visible output is not whole u64 ids"));
            }
            Ok(out
                .chunks_exact(8)
                .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
                .collect())
        })();
        match filtered {
            Ok(kept) => *ids = kept,
            Err(_) => ids.clear(),
        }
    }

    fn snapshot_visible(&self, subscriber_id: &SubscriberId, view: &Visibility) -> RawSnapshot {
        let mut inner = self.inner.borrow_mut();
        let Some(f) = inner.exports.interest.as_ref().map(|i| i.snapshot.clone()) else {
            drop(inner);
            return self.snapshot_for(subscriber_id);
        };
        let mut packed = Vec::with_capacity(
            12 + 8 * (view.visible.len() + view.entered.len() + view.left.len()),
        );
        for n in [view.visible.len(), view.entered.len(), view.left.len()] {
            packed.extend_from_slice(&(n as u32).to_le_bytes());
        }
        for id in view.visible.iter().chain(&view.entered).chain(&view.left) {
            packed.extend_from_slice(&id.to_le_bytes());
        }
        let result = (|| -> Result<Option<RawSnapshot>, String> {
            let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), &packed])?;
            match inner.call(&f, (args[0].0, args[0].1, args[1].0, args[1].1))? {
                STATUS_OK => Ok(Some(RawSnapshot::new(inner.format, inner.output()?))),
                STATUS_SAME_AS_BROADCAST => Ok(None),
                STATUS_ERR => {
                    let why = format!("pylon_snapshot_visible failed: {}", inner.output_text()?);
                    Err(inner.fail(&why))
                }
                other => Err(inner.fail(&format!("pylon_snapshot_visible returned {other}"))),
            }
        })();
        match result {
            Ok(Some(snap)) => snap,
            Ok(None) => {
                drop(inner);
                self.snapshot_for(subscriber_id)
            }
            Err(_) => inner.null_snapshot(),
        }
    }

    fn shares_visible_snapshots(&self) -> bool {
        self.inner.borrow().interest_shared
    }

    fn replicated(&self) -> Option<ReplicatedRef<'_>> {
        let mut inner = self.inner.borrow_mut();
        let f = inner.exports.replication.clone()?;
        if inner.failed.get().is_some() {
            // No more changes; keep sending what the mirror holds.
            drop(inner);
            return self
                .replication
                .get()
                .map(|_| ReplicatedRef::Cell(self.mirror.borrow()));
        }
        if !inner.in_tick {
            inner.begin_op();
        }
        let status = inner.call(&f, ()).ok()?;
        if status == 0 {
            self.replication.set(None);
            return None;
        }
        if status != 1 {
            inner.fail(&format!("pylon_replication returned {status}"));
            return None;
        }
        let out = inner.output().ok()?;
        if out.len() < 9 {
            inner.fail("pylon_replication output is shorter than its 9-byte header");
            return None;
        }
        let precision = f32::from_le_bytes(out[0..4].try_into().unwrap());
        let budget = u32::from_le_bytes(out[4..8].try_into().unwrap());
        let flags = out[8];
        self.replication.set(Some(ReplicationConfig {
            precision,
            max_bytes_per_tick: budget as usize,
            plane: if flags & 1 != 0 { Plane::XZ } else { Plane::XY },
        }));
        let mut mirror = self.mirror.borrow_mut();
        if flags & 2 != 0 {
            // A full dump replaces everything. `clear` keeps the change
            // counter running, so entities it re-creates read as new to
            // every subscriber's baseline.
            mirror.clear();
        }
        // The copy lives in host memory, outside the module's cap: apply
        // under limits, refusing the change that would pass one. A store
        // that fits in the module's 32-bit memory takes up to about twice
        // that on a 64-bit host (pointers and map nodes double).
        if let Err(e) = mirror.apply_changes_limited(
            &out[9..],
            self.limits.max_replicated_entities,
            self.limits.memory_bytes.saturating_mul(2),
        ) {
            inner.fail(&format!(
                "pylon_replication sent a change log the host refused: {e}"
            ));
            mirror.clear();
        }
        drop(mirror);
        drop(inner);
        Some(ReplicatedRef::Cell(self.mirror.borrow()))
    }

    fn replication_config(&self) -> ReplicationConfig {
        self.replication.get().unwrap_or_default()
    }

    fn lag_compensation(&self) -> Option<LagCompensation> {
        self.lag
    }

    fn apply_input_at(
        &mut self,
        subscriber_id: &SubscriberId,
        input: RawInput,
        now: Instant,
        rewind: Option<&Rewind>,
    ) -> Result<(), String> {
        check_input_size(&input)?;
        let inner = self.inner.get_mut();
        let (Some(rewind), Some(lag)) = (rewind, inner.exports.lag.clone()) else {
            return self.apply_input(subscriber_id, input, now);
        };
        inner.enter_tick();
        inner.broadcast = None;
        let args = inner.write_args(&[subscriber_id.as_str().as_bytes(), input.bytes()])?;
        inner.store.data_mut().rewind = Some(rewind.clone());
        let status = inner.call(
            &lag.apply_at,
            (
                args[0].0,
                args[0].1,
                args[1].0,
                args[1].1,
                rewind.tick(),
                rewind.now_tick(),
            ),
        );
        // Only during the call: the imports answer nothing outside it.
        inner.store.data_mut().rewind = None;
        inner.status(status?, "pylon_apply_input_at")
    }
}

// ---------------------------------------------------------------------------
// WasmShardHost: the app's shard kinds and live shards
// ---------------------------------------------------------------------------

/// Why `create` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    UnknownKind(String),
    InvalidId(String),
    Exists(String),
    LimitReached {
        kind: String,
        max: usize,
    },
    Init(String),
    /// The shard directory could not be read or written.
    Cluster(String),
    /// The requested machine is not live, or cannot be reached.
    MachineUnavailable(String),
    /// Another machine refused the create.
    Remote {
        code: String,
        message: String,
    },
}

impl CreateError {
    pub fn code(&self) -> &'static str {
        match self {
            CreateError::UnknownKind(_) => "SHARD_KIND_NOT_FOUND",
            CreateError::InvalidId(_) => "SHARD_ID_INVALID",
            CreateError::Exists(_) => "SHARD_EXISTS",
            CreateError::LimitReached { .. } => "SHARD_LIMIT_REACHED",
            CreateError::Init(_) => "SHARD_INIT_FAILED",
            CreateError::Cluster(_) => "SHARD_CLUSTER_ERROR",
            CreateError::MachineUnavailable(_) => "SHARD_MACHINE_UNAVAILABLE",
            CreateError::Remote { .. } => "SHARD_REMOTE_ERROR",
        }
    }
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CreateError::UnknownKind(k) => write!(f, "no shard kind named \"{k}\" in app.ts"),
            CreateError::InvalidId(why) => f.write_str(why),
            CreateError::Exists(id) => write!(f, "shard \"{id}\" is already running"),
            CreateError::LimitReached { kind, max } => {
                write!(
                    f,
                    "shard kind \"{kind}\" already has {max} running shards (its maxInstances)"
                )
            }
            CreateError::Init(why) => write!(f, "shard init failed: {why}"),
            CreateError::Cluster(why) => write!(f, "shard directory: {why}"),
            CreateError::MachineUnavailable(why) => f.write_str(why),
            CreateError::Remote { message, .. } => f.write_str(message),
        }
    }
}

/// A live shard, as `ctx.shards.get` reports it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShardInfo {
    pub id: String,
    pub kind: String,
    pub tick: u64,
    pub subscribers: usize,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The machine that runs it, when the app runs on several.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub machine: Option<String>,
}

/// The app's shard kinds and the shards created from them.
/// A shard that ended on this machine: stopped by `ctx.shards.stop`, stopped
/// by the idle sweep, finished on its own, or failed. A shard that stops
/// because this machine shuts down, loses its lease, or hands the shard to
/// another machine has not ended: it runs on elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardEnded {
    pub id: String,
    pub kind: String,
    /// `"stopped"`, `"idle"`, `"finished"`, or `"failed"`.
    pub reason: &'static str,
}

/// Receives [`ShardEnded`] events. Called without any host lock held.
pub type ShardEndHook = Box<dyn Fn(&ShardEnded) + Send + Sync>;

pub struct WasmShardHost {
    kinds: HashMap<String, Arc<WasmShardKind>>,
    /// Transfers in progress here, by (source shard, subscriber).
    transferring: Mutex<HashMap<(String, String), transfer::Instance>>,
    /// Players whose source refused them back and that no directory row
    /// holds; the sweep offers them again (see `transfer::retry_stranded`).
    stranded: Mutex<Vec<(crate::shard_cluster::Transfer, transfer::Instance)>>,
    /// Transfer steps whose commit is unknown, by transfer id and the side
    /// (source or target) they left holding the player.
    unsettled: Mutex<HashMap<(String, transfer::Role), transfer::Unsettled>>,
    /// Moves out of shards here that are not finished (the row holds the
    /// player, or its outcome is unknown); each round finishes them.
    waiting: Mutex<HashMap<String, (crate::shard_cluster::Transfer, transfer::Instance)>>,
    /// Transfers a call is working on right now; a round leaves them alone.
    live: Mutex<std::collections::HashSet<String>>,
    /// Each running shard's run number (see `transfer::Instance`).
    instances: Mutex<HashMap<String, u64>>,
    /// Why each running shard's module stopped, if it did: read without
    /// the shard's state lock (see `WasmSim::failure_cell`).
    failures: Mutex<HashMap<String, Failure>>,
    /// Rows from stopped sources a target refused, by id: when to offer
    /// them again.
    ownerless_retry: Mutex<HashMap<String, (Instant, String)>>,
    /// Waiting moves that failed, by id: when to try again, and the delay.
    waiting_retry: Mutex<HashMap<String, (Instant, Duration)>>,
    /// When this machine last deleted settled transfer rows.
    last_prune: Mutex<Option<Instant>>,
    /// This host, for hooks that outlive a call.
    weak_self: OnceLock<Weak<Self>>,
    /// Called when a shard ends on this machine (see [`ShardEnded`]).
    end_hook: OnceLock<ShardEndHook>,
    /// Shards the idle sweep stopped and has not removed yet.
    idle_stopped: Mutex<std::collections::HashSet<String>>,
    /// Each shard's groups, for messages to a group.
    groups: Mutex<HashMap<String, Vec<String>>>,
    /// Messages for the routing thread.
    outgoing: std::sync::mpsc::SyncSender<messages::Outgoing>,
    /// The cluster bus, when the app has one: messages travel on it.
    bus: OnceLock<Arc<dyn pylon_cluster::ClusterBus>>,
    /// A worker per other machine that messages go to, by machine id.
    peers: Mutex<HashMap<String, messages::Peer>>,
    /// Live machines and shard locations for messages, read every 2 s.
    peer_cache: Mutex<messages::PeerCache>,
    /// The app's functions, for shards' calls (see `data`).
    functions: OnceLock<Option<Weak<dyn pylon_router::FnOps>>>,
    /// Writes shards' entity fields (see `data`).
    writer: OnceLock<Arc<crate::entity_writer::EntityWriter>>,
    /// Calls for the call workers.
    calls: Arc<data::CallQueue>,
    /// Each shard's calls in flight, as function and key.
    calls_in_flight: Mutex<data::InFlight>,
    /// Entity fields waiting to be written.
    dirty: Mutex<data::Dirty>,
    /// One flush of `dirty` at a time.
    flush_lock: Mutex<()>,
    /// Shards discarded while a flush runs (None between flushes): the
    /// flush does not put back their fields. Locked after `dirty`.
    discarded_mid_flush: Mutex<Option<std::collections::HashSet<String>>>,
    /// Shards that ended here (at a sweep or at shutdown) whose last writes
    /// and placement release are in progress: no shard starts, and no
    /// hand-over or take-over places one, under these ids meanwhile.
    ending: Mutex<std::collections::HashSet<String>>,
    /// Entity writes to fail with a store error before any goes to the
    /// writer, for tests.
    #[cfg(test)]
    flush_failures: std::sync::atomic::AtomicU32,
    /// Stops the periodic flush, for tests that flush by hand.
    #[cfg(test)]
    periodic_flush_off: std::sync::atomic::AtomicBool,
    /// Runs in a flush after it takes its fields (with the number of row
    /// groups taken), before it writes them.
    #[cfg(test)]
    flush_hook: Mutex<Option<FlushHook>>,
    /// Told when a stop starts ("entered", before the own lock) and when
    /// it finds the create lock held ("create lock held"), for tests.
    #[cfg(test)]
    stop_steps: Mutex<Option<std::sync::mpsc::Sender<&'static str>>>,
    /// Transfers modules asked for after a tick: (source, subscriber, target).
    transfer_requests: std::sync::mpsc::SyncSender<(String, String, String)>,
    registry: ShardRegistry<WasmSim>,
    kind_of: RwLock<HashMap<String, String>>,
    /// When each shard last lost its last subscriber.
    idle_since: Mutex<HashMap<String, Instant>>,
    create_lock: Mutex<()>,
    stopped: AtomicBool,
    /// The directory, when the app runs on several machines.
    cluster: std::sync::OnceLock<ClusterState>,
}

/// This machine's place in the shard directory.
/// A test hook run inside a flush (see `WasmShardHost::flush_hook`).
#[cfg(test)]
type FlushHook = Box<dyn Fn(usize) + Send>;

struct ClusterState {
    dir: ShardDirectory,
    me: MachineConfig,
    save_every: Duration,
    /// This machine's lease on the directory.
    lease: Mutex<Lease>,
    /// The lease's end, as the shards' stores see it.
    clock: Arc<LeaseClock>,
    /// One save at a time: a state captured earlier is never written after
    /// one captured later (the final save at shutdown).
    save_lock: Mutex<()>,
    /// Set once when another live process holds this machine's id.
    id_conflict: AtomicBool,
    /// Shutdown's final saves are done: the heartbeat stops.
    left: AtomicBool,
    /// Held for a whole heartbeat, and by shutdown while it sets `left` and
    /// leaves: a heartbeat in flight never writes the row back after it.
    beat_lock: Mutex<()>,
    /// Shards running here, each with the epoch it was placed under. Only
    /// these are saved and released: the fence and shutdown empty it, so a
    /// shard either of them stopped keeps its placement for another machine.
    owned: Mutex<HashMap<String, i64>>,
    /// Serializes changes to what this machine holds: create, adopt, stop,
    /// and the round's check against the directory.
    own_lock: Mutex<()>,
    /// When each local shard's state was last saved.
    saved_at: Mutex<HashMap<String, Instant>>,
}

/// This machine's right to run shards (see [`shard_cluster::FENCE_AFTER`]).
struct Lease {
    /// Changes when the lease lapses, so a heartbeat already in flight
    /// cannot renew the old one.
    epoch: i64,
    /// Until when shards may run here. None until a heartbeat of this epoch
    /// reaches the directory.
    until: Option<Instant>,
    /// Shutting down: no shard starts here again.
    closed: bool,
    /// How long a lease runs after the heartbeat that renewed it was sent
    /// (the directory's [`shard_cluster::Timing::fence_after`]).
    fence_after: Duration,
}

/// A shard starts only when the lease has at least this long left.
const LEASE_MARGIN: Duration = Duration::from_secs(1);
/// How often the fence checks the lease. It touches no database, so a
/// blocked directory call never delays it.
const FENCE_EVERY: Duration = Duration::from_millis(100);

impl ClusterState {
    /// This machine as a live-machine row, before its first heartbeat lands.
    fn me_as_machine(&self) -> Machine {
        Machine {
            id: self.me.id.clone(),
            address: self.me.address.clone(),
            fly_instance: self.me.fly_instance.clone(),
            capacity: self.me.capacity,
            load: 0,
            epoch: self.lease.lock().unwrap().epoch,
            wt_hashes: crate::shard_wt::own_hashes_text(),
        }
    }

    /// `machine_id`, when it is live.
    /// Machine `machine_id` when it is live; an error when the directory
    /// could not say.
    fn live(&self, machine_id: &str) -> Result<Option<Machine>, String> {
        let live = self.dir.live_machines()?;
        Ok(live.into_iter().find(|m| m.id == machine_id))
    }

    /// The lease epoch, when the lease has at least [`LEASE_MARGIN`] left.
    fn current_epoch(&self) -> Option<i64> {
        let lease = self.lease.lock().unwrap();
        lease.startable().then_some(lease.epoch)
    }
}

impl Lease {
    /// Extend the lease for a heartbeat of `epoch` sent at `sent` that the
    /// directory accepted, answered at `now`. Returns the new end, or None
    /// when the reply authorizes nothing: it is for a lapsed epoch, it
    /// arrived after its own lease ended, or the current lease has already
    /// run out. Only the fence moves past an expired lease (a new epoch), so
    /// a shard stopped by the lapse is never taken for one that ended.
    fn renew(&mut self, epoch: i64, sent: Instant, now: Instant) -> Option<Instant> {
        let until = LeaseClock::floor(sent + self.fence_after);
        let expired = self.until.is_some_and(|u| u <= now);
        if self.epoch != epoch || until <= now || expired {
            return None;
        }
        let until = self.until.map_or(until, |u| u.max(until));
        self.until = Some(until);
        Some(until)
    }

    /// True when a shard may start here now.
    fn startable(&self) -> bool {
        !self.closed
            && self
                .until
                .is_some_and(|until| until > Instant::now() + LEASE_MARGIN)
    }
}

fn lease_error() -> CreateError {
    CreateError::Cluster(
        "this machine's lease on the shard directory is not current; try again".into(),
    )
}

impl WasmShardHost {
    /// A host for `kinds`. Starts a thread that removes stopped shards.
    pub fn new(kinds: Vec<WasmShardKind>) -> Arc<Self> {
        let (transfer_requests, requested) = std::sync::mpsc::sync_channel(transfer::REQUEST_QUEUE);
        let (outgoing, to_route) = std::sync::mpsc::sync_channel(messages::ROUTE_QUEUE);
        let host = Arc::new(Self {
            functions: OnceLock::new(),
            writer: OnceLock::new(),
            calls: Arc::new(data::CallQueue::default()),
            calls_in_flight: Mutex::new(HashMap::new()),
            dirty: Mutex::new(HashMap::new()),
            flush_lock: Mutex::new(()),
            discarded_mid_flush: Mutex::new(None),
            ending: Mutex::new(std::collections::HashSet::new()),
            #[cfg(test)]
            flush_failures: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            periodic_flush_off: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            flush_hook: Mutex::new(None),
            #[cfg(test)]
            stop_steps: Mutex::new(None),
            kinds: kinds
                .into_iter()
                .map(|k| (k.name.clone(), Arc::new(k)))
                .collect(),
            transferring: Mutex::new(HashMap::new()),
            stranded: Mutex::new(Vec::new()),
            unsettled: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            live: Mutex::new(std::collections::HashSet::new()),
            instances: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            ownerless_retry: Mutex::new(HashMap::new()),
            waiting_retry: Mutex::new(HashMap::new()),
            last_prune: Mutex::new(None),
            transfer_requests,
            weak_self: OnceLock::new(),
            end_hook: OnceLock::new(),
            idle_stopped: Mutex::new(std::collections::HashSet::new()),
            groups: Mutex::new(HashMap::new()),
            outgoing,
            bus: OnceLock::new(),
            peers: Mutex::new(HashMap::new()),
            peer_cache: Mutex::new(Default::default()),
            registry: ShardRegistry::new(),
            kind_of: RwLock::new(HashMap::new()),
            idle_since: Mutex::new(HashMap::new()),
            create_lock: Mutex::new(()),
            stopped: AtomicBool::new(false),
            cluster: std::sync::OnceLock::new(),
        });
        let _ = host.weak_self.set(Arc::downgrade(&host));
        let routing: Weak<Self> = Arc::downgrade(&host);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-messages".into())
            .spawn(move || Self::run_routing(routing, to_route));
        let transfers: Weak<Self> = Arc::downgrade(&host);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-transfers".into())
            .spawn(move || Self::run_requested_transfers(transfers, requested));
        let weak: Weak<Self> = Arc::downgrade(&host);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-sweep".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                match weak.upgrade() {
                    Some(host) if !host.stopped.load(Ordering::Acquire) => host.sweep(),
                    _ => return,
                }
            });
        host
    }

    pub fn kind_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.kinds.keys().cloned().collect();
        names.sort();
        names
    }

    /// Start shard `id` of `kind`, running the module's init with `params`.
    /// On several machines (see [`WasmShardHost::attach_cluster`]) it runs
    /// on the machine with the most free capacity.
    pub fn create(
        &self,
        kind: &str,
        id: &str,
        params: &serde_json::Value,
    ) -> Result<ShardInfo, CreateError> {
        self.create_on(kind, id, params, None)
    }

    /// [`WasmShardHost::create`] on machine `machine` when it is `Some`.
    pub fn create_on(
        &self,
        kind: &str,
        id: &str,
        params: &serde_json::Value,
        machine: Option<&str>,
    ) -> Result<ShardInfo, CreateError> {
        if !self.kinds.contains_key(kind) {
            return Err(CreateError::UnknownKind(kind.to_string()));
        }
        validate_shard_id(id)?;
        let Some(cluster) = self.cluster.get() else {
            if let Some(m) = machine {
                return Err(CreateError::MachineUnavailable(format!(
                    "this app runs on one machine; there is no machine \"{m}\""
                )));
            }
            return self.create_local(kind, id, params, None, None, None);
        };
        if self.registry.get(id).is_some_and(|s| s.is_running()) {
            return Err(CreateError::Exists(id.to_string()));
        }
        let live = cluster.dir.live_machines().map_err(CreateError::Cluster)?;
        let target = match machine {
            Some(m) => live.iter().find(|x| x.id == m).cloned().ok_or_else(|| {
                CreateError::MachineUnavailable(format!("machine \"{m}\" is not live"))
            })?,
            None => choose(&live)
                .cloned()
                .unwrap_or_else(|| cluster.me_as_machine()),
        };
        if target.id == cluster.me.id {
            return self.create_claimed(kind, id, params, machine.is_some());
        }
        let Some(address) = target.address.as_deref() else {
            return Err(CreateError::MachineUnavailable(format!(
                "machine \"{}\" has no address (set PYLON_SHARD_ADVERTISE_URL)",
                target.id
            )));
        };
        let op = RemoteOp::Create {
            kind: kind.to_string(),
            id: id.to_string(),
            params: params.clone(),
            pinned: machine.is_some(),
        };
        match shard_cluster::call(&target.id, address, &op) {
            Ok(RemoteReply::Ok(v)) => serde_json::from_value(v)
                .map_err(|e| CreateError::Cluster(format!("bad reply from {}: {e}", target.id))),
            // Known codes keep their meaning, so a caller that catches
            // SHARD_EXISTS still does when the shard is on another machine.
            Ok(RemoteReply::Err { code, message }) => Err(match code.as_str() {
                "SHARD_EXISTS" => CreateError::Exists(id.to_string()),
                "SHARD_LIMIT_REACHED" => CreateError::LimitReached {
                    kind: kind.to_string(),
                    max: self.kinds[kind].limits.max_instances,
                },
                "SHARD_INIT_FAILED" => CreateError::Init(message),
                _ => CreateError::Remote { code, message },
            }),
            Err(e) => Err(CreateError::MachineUnavailable(e)),
        }
    }

    /// Place the shard on this machine in the directory, then start it.
    fn create_claimed(
        &self,
        kind: &str,
        id: &str,
        params: &serde_json::Value,
        pinned: bool,
    ) -> Result<ShardInfo, CreateError> {
        let cluster = self
            .cluster
            .get()
            .expect("create_claimed runs in a cluster");
        let _own = cluster.own_lock.lock().unwrap();
        if self.stopped.load(Ordering::Acquire) {
            return Err(lease_error());
        }
        let epoch = cluster.current_epoch().ok_or_else(lease_error)?;
        let spec = &self.kinds[kind];
        let placement = Placement {
            shard_id: id.to_string(),
            kind: kind.to_string(),
            params: params.clone(),
            machine_id: cluster.me.id.clone(),
            pinned,
            failed: None,
            epoch,
        };
        self.claim_and_start(cluster, &placement, spec.limits.max_instances)
    }

    fn claim_and_start(
        &self,
        cluster: &ClusterState,
        placement: &Placement,
        max: usize,
    ) -> Result<ShardInfo, CreateError> {
        let (kind, id, params) = (&placement.kind, &placement.shard_id, &placement.params);
        match cluster
            .dir
            .claim(placement, max)
            .map_err(CreateError::Cluster)?
        {
            Claim::Claimed => {}
            Claim::Taken => return Err(CreateError::Exists(id.to_string())),
            Claim::LimitReached => {
                return Err(CreateError::LimitReached {
                    kind: kind.to_string(),
                    max,
                })
            }
        }
        self.create_local(kind, id, params, None, Some(placement.epoch), None)
            .inspect_err(|_| {
                let _ = cluster.dir.release(id, &cluster.me.id, placement.epoch);
            })
    }

    /// Start the shard in this process, from `state` when given. In a
    /// cluster, `epoch` is the lease epoch it is placed under, and it starts
    /// only while that lease is current.
    fn create_local(
        &self,
        kind: &str,
        id: &str,
        params: &serde_json::Value,
        state: Option<&[u8]>,
        epoch: Option<i64>,
        resume: Option<&transfer::ResumePlan>,
    ) -> Result<ShardInfo, CreateError> {
        let spec = self
            .kinds
            .get(kind)
            .ok_or_else(|| CreateError::UnknownKind(kind.to_string()))?;
        validate_shard_id(id)?;
        let _guard = self.create_lock.lock().unwrap();
        if let Some(existing) = self.registry.get(id) {
            if existing.is_running() {
                return Err(CreateError::Exists(id.to_string()));
            }
        }
        // Its previous run is still writing its last fields and releasing
        // its placement: try again shortly (a Cluster error, so an adoption
        // does not mark the placement failed).
        if self.ending.lock().unwrap().contains(id) {
            return Err(CreateError::Cluster(format!(
                "shard {id} is ending on this machine; try again shortly"
            )));
        }
        // In a cluster the directory counts every machine's shards (see
        // `create_claimed`); here, count only running shards, so a stopped
        // one waiting for the sweep does not hold a slot.
        if self.cluster.get().is_none() {
            let running = self
                .kind_of
                .read()
                .unwrap()
                .iter()
                .filter(|(sid, k)| {
                    k.as_str() == kind && self.registry.get(sid).is_some_and(|s| s.is_running())
                })
                .count();
            if running >= spec.limits.max_instances {
                return Err(CreateError::LimitReached {
                    kind: kind.to_string(),
                    max: spec.limits.max_instances,
                });
            }
        }
        let sim = match state {
            Some(state) => spec.restore(id, params, state),
            None => spec.instantiate(id, params),
        }
        .map_err(|why| {
            // The lease ran out during init or restore, or changed since this
            // start was authorized: the module did not refuse, so the start
            // can be tried again. A module's own errors always carry a
            // prefix, so it cannot produce the bare lease message.
            let lease_changed = self
                .cluster
                .get()
                .is_some_and(|c| Some(c.lease.lock().unwrap().epoch) != epoch);
            if why == LEASE_LAPSED || lease_changed {
                lease_error()
            } else {
                CreateError::Init(why)
            }
        })?;
        let failure = sim.failure_cell();
        let shard = Shard::new(id, sim, spec.config.clone());
        if spec.transfers() || spec.messages() || spec.calls() || spec.writes() {
            // After each tick: the players the module wants moved go to the
            // transfer thread, and its messages to the routing thread (both
            // take locks this hook runs under); its calls go to the call
            // workers, and its writes to the buffer.
            let requests = self.transfer_requests.clone();
            let host = self.weak_self.get().cloned();
            let source = id.to_string();
            let (transfers, sends) = (spec.transfers(), spec.messages());
            let (calls, writes) = (spec.calls(), spec.writes());
            shard.set_on_tick(move |sim, _| {
                let host_now = || host.as_ref().and_then(|w| w.upgrade());
                if calls {
                    // Every tick, with no calls too: answered calls are
                    // cleared once the module has their results.
                    match sim.calls() {
                        Ok(list) => {
                            if let Some(host) = host_now() {
                                host.take_calls(&source, list);
                            }
                        }
                        Err(e) => tracing::warn!("[shard {source}] calls: {e}"),
                    }
                }
                if writes {
                    match sim.writes() {
                        Ok(list) if !list.is_empty() => {
                            if let Some(host) = host_now() {
                                host.take_writes(&source, list);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!("[shard {source}] writes: {e}"),
                    }
                }
                if transfers {
                    match sim.transfer_requests() {
                        Ok(list) => {
                            for (sid, to) in list {
                                if requests.try_send((source.clone(), sid, to)).is_err() {
                                    tracing::warn!(
                                        "[shard {source}] too many moves waiting; dropped one (the module may ask again)"
                                    );
                                }
                            }
                        }
                        Err(e) => tracing::warn!("[shard {source}] transfer requests: {e}"),
                    }
                }
                if sends {
                    match sim.outbox() {
                        Ok(Some(outbox)) => {
                            if let Some(host) = host.as_ref().and_then(|w| w.upgrade()) {
                                host.take_outbox(&source, outbox);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!("[shard {source}] outbox: {e}"),
                    }
                }
            });
        }
        let info = ShardInfo {
            id: id.to_string(),
            kind: kind.to_string(),
            tick: shard.tick_number(),
            subscribers: 0,
            running: true,
            error: None,
            machine: self.cluster.get().map(|c| c.me.id.clone()),
        };
        // The lease check and the start are one step under the lease lock,
        // which the fence takes to stop everything: a shard never starts
        // after the fence ran.
        static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let serial = RUNS.fetch_add(1, Ordering::Relaxed);
        let (_lease, run_epoch) = match self.cluster.get() {
            Some(c) => {
                let lease = c.lease.lock().unwrap();
                let current = lease.startable();
                let Some(epoch) = epoch.filter(|&e| current && e == lease.epoch) else {
                    return Err(lease_error());
                };
                c.owned.lock().unwrap().insert(id.to_string(), epoch);
                (Some(lease), epoch)
            }
            None => (None, 0),
        };
        self.instances
            .lock()
            .unwrap()
            .insert(id.to_string(), serial);
        // Moves a crash left open: in place before any input reaches it.
        if let Some(plan) = resume {
            let at = transfer::Instance {
                epoch: run_epoch,
                serial,
            };
            self.apply_resume_plan(&shard, at, plan);
        }
        self.kind_of
            .write()
            .unwrap()
            .insert(id.to_string(), kind.to_string());
        self.idle_since.lock().unwrap().remove(id);
        {
            // The run and its failure cell change together: info reads both
            // under this lock.
            let mut failures = self.failures.lock().unwrap();
            failures.insert(id.to_string(), failure);
            self.registry.insert(shard);
        }
        tracing::info!(
            "[shard {id}] started ({kind}{})",
            if state.is_some() {
                ", from saved state"
            } else {
                ""
            }
        );
        Ok(info)
    }

    /// Call `hook` for every shard that ends on this machine. Set once;
    /// later calls are ignored.
    pub fn on_shard_end(&self, hook: ShardEndHook) {
        let _ = self.end_hook.set(hook);
    }

    fn notify_ended(&self, events: Vec<ShardEnded>) {
        let Some(hook) = self.end_hook.get() else {
            return;
        };
        for event in &events {
            hook(event);
        }
    }

    /// [`Self::stop_local`] for a stop someone asked for: the `"stopped"`
    /// event when it removed the shard. The caller reports it once no lock
    /// is held and the shard's last writes are out.
    fn stop_local_requested(&self, id: &str) -> (bool, Option<ShardEnded>) {
        let kind = self.kind_of.read().unwrap().get(id).cloned();
        let stopped = self.stop_local(id);
        let event = kind.filter(|_| stopped).map(|kind| ShardEnded {
            id: id.to_string(),
            kind,
            reason: "stopped",
        });
        (stopped, event)
    }

    /// Stop and remove a shard. Its subscribers' connections close. On
    /// several machines, the machine that runs it stops it.
    pub fn stop(&self, id: &str) -> bool {
        self.stop_where(id, true)
    }

    /// Stop `id` (see [`Self::stop_where_ended`]), then report the end.
    fn stop_where(&self, id: &str, forward: bool) -> bool {
        let (stopped, event) = self.stop_where_ended(id, forward);
        self.notify_ended(event.into_iter().collect());
        stopped
    }

    /// Stop `id`. With `forward`, a shard another live machine runs is
    /// stopped there; a request from another machine passes false, and
    /// acts only on this machine's shard and placement. Returns the end
    /// event when this machine stopped the shard.
    fn stop_where_ended(&self, id: &str, forward: bool) -> (bool, Option<ShardEnded>) {
        let Some(c) = self.cluster.get() else {
            if self.registry.get(id).is_none() {
                return (false, None);
            }
            return self.stop_local_requested(id);
        };
        #[cfg(test)]
        let step = |name: &'static str| {
            if let Some(tx) = self.stop_steps.lock().unwrap().as_ref() {
                let _ = tx.send(name);
            }
        };
        #[cfg(test)]
        step("entered");
        let own = c.own_lock.lock().unwrap();
        // Read under the create lock, which the sweep holds from removing a
        // stopped shard until it reserves its id: an id with its last
        // writes pending is either registered or ending here.
        let running = {
            #[cfg(test)]
            if matches!(
                self.create_lock.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ) {
                step("create lock held");
            }
            let _guard = self.create_lock.lock().unwrap();
            self.registry.get(id).is_some()
        };
        if running {
            let (stopped, event) = self.stop_local_requested(id);
            c.saved_at.lock().unwrap().remove(id);
            let held = c.owned.lock().unwrap().remove(id);
            if let Some(epoch) = held {
                // stop_local tried once; out of `owned`, a periodic flush
                // no longer takes what is left. The retries run without the
                // own lock (a database stall would hold up every placement
                // change here), with the id reserved so no run of it starts.
                self.ending.lock().unwrap().insert(id.to_string());
                drop(own);
                self.final_writes(id);
                let _guard = self.create_lock.lock().unwrap();
                if let Err(e) = c.dir.release(id, &c.me.id, epoch) {
                    tracing::warn!("[shard {id}] could not release its placement: {e}");
                }
                self.ending.lock().unwrap().remove(id);
                return (stopped, event);
            }
            // A copy the fence stopped: its placement is from an earlier
            // lease, and is removed below.
        }
        let placement = match c.dir.placement(id) {
            Ok(Some(p)) => p,
            Ok(None) => return (false, None),
            Err(e) => {
                tracing::warn!("[shard {id}] stop: directory lookup failed: {e}");
                return (false, None);
            }
        };
        if placement.machine_id == c.me.id {
            // Ending here: the stop, sweep or shutdown writing its last
            // fields releases the placement after them.
            if self.ending.lock().unwrap().contains(id) {
                return (false, None);
            }
            // Placed here but not running (it failed to start, or it is
            // from an earlier lease): remove exactly that placement, so no
            // machine starts it again.
            let released = c
                .dir
                .release(id, &placement.machine_id, placement.epoch)
                .unwrap_or(false);
            return (released, None);
        }
        if !forward {
            return (false, None);
        }
        let owner = match c.live(&placement.machine_id) {
            Ok(owner) => owner,
            Err(e) => {
                tracing::warn!("[shard {id}] stop: machine lookup failed: {e}");
                return (false, None);
            }
        };
        // Another machine stopping it reports the end there.
        let stopped = match owner {
            // Its machine runs it: that machine stops it.
            Some(m) if m.epoch == placement.epoch => {
                let Some(address) = m.address else {
                    tracing::warn!(
                        "[shard {id}] not stopped: machine {} runs it and has no address",
                        m.id
                    );
                    return (false, None);
                };
                drop(own);
                let op = RemoteOp::Stop { id: id.to_string() };
                match shard_cluster::call(&m.id, &address, &op) {
                    Ok(RemoteReply::Ok(v)) => v.as_bool().unwrap_or(false),
                    Ok(RemoteReply::Err { message, .. }) | Err(message) => {
                        tracing::warn!("[shard {id}] stop on {} failed: {message}", m.id);
                        false
                    }
                }
            }
            // On a dead machine, or placed under an earlier lease of a live
            // one: remove exactly that placement, so no machine starts it
            // again. A machine that took it over meanwhile keeps it.
            _ => c
                .dir
                .release(id, &placement.machine_id, placement.epoch)
                .unwrap_or(false),
        };
        (stopped, None)
    }

    /// Stop and remove a shard running in this process.
    fn stop_local(&self, id: &str) -> bool {
        // Serialized with create and the sweep, so a stop never removes the
        // bookkeeping of a shard created under the same id meanwhile.
        let _guard = self.create_lock.lock().unwrap();
        // Its last tick ends first (a tick hook never takes the create
        // lock), so the flush below has its last writes.
        if let Some(shard) = self.registry.get(id) {
            shard.stop_and_wait();
        }
        self.instances.lock().unwrap().remove(id);
        self.failures.lock().unwrap().remove(id);
        self.forget_groups(id);
        let removed = self.registry.remove(id);
        self.kind_of.write().unwrap().remove(id);
        self.idle_since.lock().unwrap().remove(id);
        self.idle_stopped.lock().unwrap().remove(id);
        drop(_guard);
        self.forget_calls(id);
        // Its last writes, before another machine may start it and read
        // them.
        self.flush_writes(data::Flush::Shard(id));
        removed
    }

    /// A shard, on this machine or (in a cluster) any live one.
    pub fn info(&self, id: &str) -> Option<ShardInfo> {
        if let Some(info) = self.info_local(id) {
            return Some(info);
        }
        let c = self.cluster.get()?;
        let placement = c.dir.placement(id).ok()??;
        let not_running = |why: String| ShardInfo {
            id: id.to_string(),
            kind: placement.kind.clone(),
            tick: 0,
            subscribers: 0,
            running: false,
            error: Some(why),
            machine: Some(placement.machine_id.clone()),
        };
        if let Some(why) = &placement.failed {
            return Some(not_running(format!(
                "machine {} could not start it: {why}",
                placement.machine_id
            )));
        }
        if placement.machine_id == c.me.id {
            // Placed here and not running yet: this machine starts it on its
            // next round.
            return Some(not_running("starting on this machine".into()));
        }
        let Ok(owner) = c.live(&placement.machine_id) else {
            return None;
        };
        match owner {
            Some(Machine {
                id: machine,
                address: Some(address),
                ..
            }) => {
                match shard_cluster::call(&machine, &address, &RemoteOp::Get { id: id.to_string() })
                {
                    Ok(RemoteReply::Ok(v)) => serde_json::from_value(v).ok(),
                    _ => None,
                }
            }
            Some(_) => None,
            // On a dead machine: failover starts it again soon.
            None => Some(not_running(format!(
                "machine {} stopped responding; the shard is starting again on another machine",
                placement.machine_id
            ))),
        }
    }

    /// A shard running in this process.
    fn info_local(&self, id: &str) -> Option<ShardInfo> {
        // The shard and its failure cell from the same run (a new run
        // replaces both under this lock).
        // `kind_of` first: the sweep takes it before `failures`.
        let kind = self.kind_of.read().unwrap().get(id).cloned()?;
        let failures = self.failures.lock().unwrap();
        let shard = self.registry.get(id)?;
        // Not under the state lock: a mutation holding the database's write
        // lock can ask while a move holds the state and waits on that lock.
        let error = failures.get(id).and_then(Failure::get);
        drop(failures);
        Some(ShardInfo {
            id: id.to_string(),
            kind,
            tick: shard.tick_number(),
            subscribers: shard.subscriber_count(),
            running: shard.is_running(),
            error,
            machine: self.cluster.get().map(|c| c.me.id.clone()),
        })
    }

    /// Every shard: this machine's, and in a cluster every live machine's.
    pub fn list(&self) -> Vec<ShardInfo> {
        let mut out = self.list_local();
        if let Some(c) = self.cluster.get() {
            if let Ok(live) = c.dir.live_machines() {
                for m in live.iter().filter(|m| m.id != c.me.id) {
                    let Some(address) = &m.address else { continue };
                    match shard_cluster::call(&m.id, address, &RemoteOp::List) {
                        Ok(RemoteReply::Ok(v)) => out.extend(
                            serde_json::from_value::<Vec<ShardInfo>>(v).unwrap_or_default(),
                        ),
                        other => tracing::warn!("[shards] list on {} failed: {other:?}", m.id),
                    }
                }
            }
            out.sort_by(|a, b| a.id.cmp(&b.id));
            out.dedup_by(|a, b| a.id == b.id);
        }
        out
    }

    fn list_local(&self) -> Vec<ShardInfo> {
        let mut ids = self.registry.ids();
        ids.sort();
        ids.iter().filter_map(|id| self.info_local(id)).collect()
    }

    /// Stop every shard, for a graceful shutdown. In a cluster, each held
    /// shard saves its state after its last tick, then this machine leaves
    /// the directory, so the others start its shards at once from their
    /// latest state.
    pub fn stop_all(&self) {
        self.stopped.store(true, Ordering::Release);
        let Some(c) = self.cluster.get() else {
            // Every tick finishes first, so the last writes are buffered.
            for id in self.registry.ids() {
                if let Some(shard) = self.registry.get(&id) {
                    shard.stop_and_wait();
                }
                // Shutdown is not an end: no end event.
                self.stop_local(&id);
            }
            self.flush_writes(data::Flush::All);
            return;
        };
        // No create, adoption, or stop runs from here on, and no shard
        // starts here again.
        let _own = c.own_lock.lock().unwrap();
        c.lease.lock().unwrap().closed = true;
        // Take the held shards with their handles, under the create lock the
        // sweep releases under: the sweep releases only held shards, so none
        // of these loses its placement, and the handles outlive the sweep
        // removing them from the registry.
        let held: Vec<(String, i64, Arc<Shard<WasmSim>>, bool)> = {
            let _create = self.create_lock.lock().unwrap();
            // Every held shard stops ticking first, while it is still held:
            // its last ticks' entity writes are buffered under its lease
            // (a write from a shard no longer held is not taken).
            let ids: Vec<String> = c.owned.lock().unwrap().keys().cloned().collect();
            for id in &ids {
                if let Some(shard) = self.registry.get(id) {
                    shard.pause();
                }
            }
            let owned: Vec<(String, i64)> = c.owned.lock().unwrap().drain().collect();
            owned
                .into_iter()
                .filter_map(|(id, epoch)| {
                    let shard = self.registry.get(&id)?;
                    let saves = self.saves_state(&id);
                    Some((id, epoch, shard, saves))
                })
                .collect()
        };
        // A held shard that stopped before the sweep removed it is not
        // handed over or saved to run again. One that ended here gets its
        // last writes and its placement released, as the sweep does. One
        // that stopped because the lease lapsed keeps its placement (and
        // its saved state) for the machine that takes it over; its writes
        // are not this machine's to make.
        let (held, stopped): (Vec<_>, Vec<_>) = held
            .into_iter()
            .partition(|(_, _, shard, _)| shard.is_running());
        let mut ended = Vec::new();
        for (id, epoch, shard, _) in stopped {
            if Self::ended_here(c, &shard, epoch) {
                ended.push(id);
            } else {
                tracing::warn!("[shard {id}] stopped when its lease lapsed; its placement stays");
                self.discard_writes(&id);
            }
        }
        self.ending.lock().unwrap().extend(ended.iter().cloned());
        for id in ended {
            self.end_placement(c, &id);
        }
        // Each held shard goes to another machine with its clients, while
        // the drain time lasts (see drain.rs).
        let held = self.drain(c, held);
        for id in self.registry.ids() {
            if let Some(shard) = self.registry.get(&id) {
                shard.stop();
            }
        }
        // The heartbeat thread keeps renewing the lease until the final
        // saves are done: they run under it.
        for (id, epoch, shard, saves) in &held {
            shard.stop_and_wait();
            if *saves {
                self.save_shard(c, id, *epoch, shard);
            }
        }
        for id in self.registry.ids() {
            self.stop_local(&id);
        }
        // The sweep's last writes and placement releases for shards that
        // ended: done before this machine leaves, or another machine would
        // start them again.
        let waited = Instant::now();
        while !self.ending.lock().unwrap().is_empty() && waited.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.flush_writes(data::Flush::All);
        let _beat = c.beat_lock.lock().unwrap();
        c.left.store(true, Ordering::Release);
        let epoch = c.lease.lock().unwrap().epoch;
        if let Err(e) = c.dir.leave(&c.me.id, epoch) {
            tracing::warn!("[shards] could not leave the directory: {e}");
        }
    }

    // -- Several machines ------------------------------------------------

    /// Run shards through the shard directory: on several machines in
    /// Postgres, or on this one in the app's SQLite file. Starts three
    /// threads: one renews this machine's lease, one stops
    /// every shard when the lease lapses, and one saves shard state, stops
    /// shards no longer placed here, and starts orphaned shards (their
    /// machine died, left, restarted, or lost its lease) whose new home is
    /// this machine.
    pub fn attach_cluster(self: &Arc<Self>, dir: ShardDirectory, me: MachineConfig) {
        let timing = dir.timing();
        let save_every = std::env::var("PYLON_SHARD_SAVE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&s| s > 0)
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(5));
        tracing::info!(
            "[shards] machine {} in the shard directory (address {}, capacity {})",
            me.id,
            me.address.as_deref().unwrap_or("none"),
            me.capacity
        );
        let clock = Arc::new(LeaseClock::default());
        for kind in self.kinds.values() {
            kind.set_lease_clock(Arc::clone(&clock));
        }
        if self
            .cluster
            .set(ClusterState {
                dir,
                me,
                save_every,
                lease: Mutex::new(Lease {
                    epoch: shard_cluster::new_epoch(),
                    until: None,
                    closed: false,
                    fence_after: timing.fence_after,
                }),
                clock: Arc::clone(&clock),
                save_lock: Mutex::new(()),
                id_conflict: AtomicBool::new(false),
                left: AtomicBool::new(false),
                beat_lock: Mutex::new(()),
                owned: Mutex::new(HashMap::new()),
                own_lock: Mutex::new(()),
                saved_at: Mutex::new(HashMap::new()),
            })
            .is_err()
        {
            return;
        }
        // Runs through shutdown until the final saves are done.
        let beat: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-heartbeat".into())
            .spawn(move || loop {
                match beat.upgrade() {
                    Some(host)
                        if !host
                            .cluster
                            .get()
                            .is_some_and(|c| c.left.load(Ordering::Acquire)) =>
                    {
                        host.heartbeat()
                    }
                    _ => return,
                }
                std::thread::sleep(timing.heartbeat);
            });
        let fence: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-fence".into())
            .spawn(move || loop {
                match fence.upgrade() {
                    Some(host) if !host.stopped.load(Ordering::Acquire) => host.fence(),
                    _ => return,
                }
                std::thread::sleep(FENCE_EVERY);
            });
        let round: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("pylon-shard-cluster".into())
            .spawn(move || loop {
                match round.upgrade() {
                    Some(host) if !host.stopped.load(Ordering::Acquire) => host.cluster_round(),
                    _ => return,
                }
                std::thread::sleep(Duration::from_secs(1));
            });
    }

    /// The machine id when the host runs in a cluster.
    pub fn machine_id(&self) -> Option<&str> {
        self.cluster.get().map(|c| c.me.id.as_str())
    }

    /// Renew the lease. The lease runs from when the heartbeat was SENT:
    /// the directory writes it later than that, so every other machine
    /// counts this one live for longer than this machine runs shards.
    fn heartbeat(&self) {
        let Some(c) = self.cluster.get() else { return };
        let _beat = c.beat_lock.lock().unwrap();
        if c.left.load(Ordering::Acquire) {
            return;
        }
        let (epoch, closed) = {
            let lease = c.lease.lock().unwrap();
            (lease.epoch, lease.closed)
        };
        // Shutting down: no room for new shards or hand-overs.
        let me = if closed {
            MachineConfig {
                capacity: 0,
                ..c.me.clone()
            }
        } else {
            c.me.clone()
        };
        let sent = Instant::now();
        match c.dir.heartbeat(&me, epoch) {
            Ok(true) => {
                if c.id_conflict.swap(false, Ordering::Relaxed) {
                    tracing::info!("[shards] machine id {} is free; joining", c.me.id);
                }
                // A WebTransport client may reach any machine: it gets every
                // live machine's certificate hashes.
                if crate::shard_wt::is_running() {
                    if let Ok(machines) = c.dir.live_machines() {
                        crate::shard_wt::set_cluster_hashes(
                            machines.iter().filter_map(|m| m.wt_hashes.as_deref()),
                        );
                    }
                }
                let mut lease = c.lease.lock().unwrap();
                if let Some(until) = lease.renew(epoch, sent, Instant::now()) {
                    c.clock.set(Some(until));
                }
            }
            Ok(false) => {
                if !c.id_conflict.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "[shards] machine id {} is held by another live process; waiting until it \
                         leaves or is silent for {:?}",
                        c.me.id,
                        c.dir.timing().dead_after
                    );
                }
            }
            Err(e) => tracing::warn!("[shards] heartbeat failed: {e}"),
        }
    }

    /// Stop every shard when the lease has lapsed, and take a new epoch.
    /// Other machines may start these shards once the directory counts this
    /// machine dead; by then they are stopped here, with no tick running.
    fn fence(&self) {
        let Some(c) = self.cluster.get() else { return };
        let stopping: Vec<(String, Arc<Shard<WasmSim>>)> = {
            let mut lease = c.lease.lock().unwrap();
            if lease.until.is_none_or(|until| Instant::now() < until) {
                return;
            }
            lease.until = None;
            lease.epoch = shard_cluster::new_epoch();
            // A guest call from here on is refused, and one running now is
            // interrupted.
            c.clock.set(None);
            // Every held shard, running or not: one whose guest call was
            // just refused has stopped on its own already.
            let held: Vec<String> = c.owned.lock().unwrap().drain().map(|(id, _)| id).collect();
            held.into_iter()
                .filter_map(|id| self.registry.get(&id).map(|s| (id, s)))
                .collect()
        };
        for (_, shard) in &stopping {
            shard.stop();
        }
        for (id, shard) in &stopping {
            shard.stop_and_wait();
            // Another machine may start it: its writes are not ours to make.
            self.discard_writes(id);
            tracing::warn!(
                "[shard {id}] stopped: this machine's lease on the shard directory lapsed"
            );
        }
    }

    /// One pass of the cluster thread.
    fn cluster_round(&self) {
        let Some(c) = self.cluster.get() else { return };
        if c.current_epoch().is_none() {
            return;
        }
        // What runs here against the directory: a shard whose placement is
        // gone or not ours (another machine released it) stops.
        {
            let _own = c.own_lock.lock().unwrap();
            let placed = match c.dir.placements_on(&c.me.id) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("[shards] directory read failed: {e}");
                    return;
                }
            };
            let valid: std::collections::HashSet<(&str, i64)> = placed
                .iter()
                .map(|p| (p.shard_id.as_str(), p.epoch))
                .collect();
            let held: Vec<(String, i64)> = c
                .owned
                .lock()
                .unwrap()
                .iter()
                .map(|(id, e)| (id.clone(), *e))
                .collect();
            for (id, epoch) in held {
                if !valid.contains(&(id.as_str(), epoch)) {
                    tracing::warn!("[shard {id}] no longer placed here; stopping this copy");
                    c.owned.lock().unwrap().remove(&id);
                    if let Some(shard) = self.registry.get(&id) {
                        shard.stop_and_wait();
                    }
                    // The copy that runs now writes the rows.
                    self.discard_writes(&id);
                    self.stop_local(&id);
                }
            }
            // Placed here under the current lease with nothing running: an
            // adoption that failed after its takeover (a directory error, or
            // the lease briefly too short to start). Start it again.
            if let Some(epoch) = c.current_epoch() {
                for p in &placed {
                    let held = c.owned.lock().unwrap().contains_key(&p.shard_id);
                    // An ended shard whose placement the sweep is about to
                    // release is not started again.
                    let ending = self.ending.lock().unwrap().contains(&p.shard_id);
                    if p.epoch != epoch || held || ending || p.failed.is_some() {
                        continue;
                    }
                    if self
                        .registry
                        .get(&p.shard_id)
                        .is_some_and(|s| s.is_running())
                    {
                        continue;
                    }
                    tracing::info!(
                        "[shard {}] placed here and not running; starting it",
                        p.shard_id
                    );
                    if let Err(e) = self.adopt(p, epoch) {
                        tracing::error!("[shard {}] could not start: {e}", p.shard_id);
                    }
                }
            }
        }
        // Save state that is due.
        let held: Vec<(String, i64)> = c
            .owned
            .lock()
            .unwrap()
            .iter()
            .map(|(id, e)| (id.clone(), *e))
            .collect();
        for (id, epoch) in held {
            let due = c
                .saved_at
                .lock()
                .unwrap()
                .get(&id)
                .is_none_or(|at| at.elapsed() >= c.save_every);
            if due {
                self.save_one(c, &id, epoch);
            }
        }
        // Transfers whose source runs here and that nothing finished.
        if let Some(epoch) = c.current_epoch() {
            self.settle_transfers(epoch);
        }
        // Failover: each orphan has one new home; this machine takes the
        // ones whose home it is.
        let round_started = Instant::now();
        let Ok(live) = c.dir.live_machines() else {
            return;
        };
        let Some(epoch) = c.current_epoch() else {
            return;
        };
        if !live.iter().any(|m| m.id == c.me.id && m.epoch == epoch) {
            return;
        }
        let Ok(orphans) = c.dir.orphans() else {
            return;
        };
        for orphan in orphans {
            if round_started.elapsed() >= Duration::from_secs(3) {
                break;
            }
            if !self.may_take_orphan(c, &orphan.shard_id, &live) {
                continue;
            }
            let _own = c.own_lock.lock().unwrap();
            let Some(epoch) = c.current_epoch() else {
                return;
            };
            match c.dir.take_over(&orphan, &c.me.id, epoch) {
                Ok(true) => match orphan_takeover(&orphan, &c.me.id) {
                    OrphanTakeover::Skip(note) => tracing::warn!("{note}"),
                    OrphanTakeover::Start(note) => {
                        tracing::info!("{note}");
                        match self.adopt(&orphan, epoch) {
                            Ok(_) => tracing::info!(
                                "[shard {}] took over from machine {}",
                                orphan.shard_id,
                                orphan.machine_id
                            ),
                            Err(e) => {
                                tracing::error!("[shard {}] could not start: {e}", orphan.shard_id)
                            }
                        }
                    }
                },
                Ok(false) => {}
                Err(e) => tracing::warn!("[shard {}] take over failed: {e}", orphan.shard_id),
            }
        }
    }

    /// Save one local shard's state to the directory (see
    /// [`WasmShardHost::save_shard`]).
    fn save_one(&self, c: &ClusterState, id: &str, epoch: i64) {
        if !self.saves_state(id) {
            return;
        }
        if let Some(shard) = self.registry.get(id) {
            self.save_shard(c, id, epoch, &shard);
        }
    }

    /// True when shard `id`'s module keeps state.
    fn saves_state(&self, id: &str) -> bool {
        self.kind_of
            .read()
            .unwrap()
            .get(id)
            .is_some_and(|k| self.kinds[k].saves_state())
    }

    /// Save `shard`'s state (its module keeps state), when this machine
    /// still holds it under `epoch`. The capture and the write run under the
    /// save lock, so saves land in the order they were captured.
    fn save_shard(&self, c: &ClusterState, id: &str, epoch: i64, shard: &Shard<WasmSim>) {
        let _save = c.save_lock.lock().unwrap();
        // A transfer step on it whose commit is unknown: its last save is
        // the one that matches the row, so none until the step settles.
        if self.unsettled_on(id) {
            return;
        }
        c.saved_at
            .lock()
            .unwrap()
            .insert(id.to_string(), Instant::now());
        match shard.with_state(|sim| sim.save()) {
            Ok(Some(state)) => match c.dir.save_state(id, &c.me.id, epoch, &state) {
                Ok(true) => {}
                Ok(false) => tracing::warn!("[shard {id}] not saved: no longer placed here"),
                Err(e) => tracing::warn!("[shard {id}] save failed: {e}"),
            },
            Ok(None) => {}
            Err(e) => tracing::warn!("[shard {id}] save failed: {e}"),
        }
    }

    /// Start orphan `p`, which this machine just took over under `epoch`,
    /// from its saved state when there is one. The caller holds the own
    /// lock. A shard whose module cannot start it is marked failed, with its
    /// state kept, so an operator can see why; a lapsed lease or a failed
    /// directory read leaves it for a later round.
    fn adopt(&self, p: &Placement, epoch: i64) -> Result<ShardInfo, String> {
        let c = self.cluster.get().expect("adopt runs in a cluster");
        // A transfer step holds the save lock through its commit: the state
        // and moves read here are ones no step is halfway through.
        let _save = c.save_lock.lock().unwrap();
        let Some(state) = c.dir.load_owned_state(&p.shard_id, &c.me.id, epoch)? else {
            return Err("no longer placed here".into());
        };
        let saves = self.kinds.get(&p.kind).is_some_and(|k| k.saves_state());
        // Its moves a crash left unfinished, read before it starts; when the
        // directory cannot say, it starts in a later round.
        let plan = self.resume_plan(&p.shard_id)?;
        let started = self.create_local(
            &p.kind,
            &p.shard_id,
            &p.params,
            state.as_deref().filter(|_| saves),
            Some(epoch),
            Some(&plan),
        );
        match started {
            Ok(info) => Ok(info),
            Err(e @ CreateError::Cluster(_)) => Err(e.to_string()),
            Err(e) => {
                let why = e.to_string();
                let _ = c.dir.mark_failed(&p.shard_id, &c.me.id, epoch, &why);
                Err(why)
            }
        }
    }

    /// Run an operation another machine sent, on this machine only.
    pub fn run_remote(&self, op: RemoteOp) -> RemoteReply {
        let err = |e: CreateError| RemoteReply::Err {
            code: e.code().to_string(),
            message: e.to_string(),
        };
        let json = |info: &ShardInfo| serde_json::to_value(info).unwrap_or_default();
        let Some(c) = self.cluster.get() else {
            return RemoteReply::Err {
                code: "SHARD_CLUSTER_ERROR".into(),
                message: "this machine is not in the shard directory".into(),
            };
        };
        match op {
            RemoteOp::Create {
                kind,
                id,
                params,
                pinned,
            } => {
                if !self.kinds.contains_key(&kind) {
                    return err(CreateError::UnknownKind(kind));
                }
                if let Err(e) = validate_shard_id(&id) {
                    return err(e);
                }
                match self.create_claimed(&kind, &id, &params, pinned) {
                    Ok(info) => RemoteReply::Ok(json(&info)),
                    Err(e) => err(e),
                }
            }
            // Stop what runs here, or forget a placement on this machine
            // with nothing running. Never passed on again.
            RemoteOp::Stop { id } => {
                // Only this machine's shard and placement: never passed on
                // again.
                RemoteReply::Ok(serde_json::json!(self.stop_where(&id, false)))
            }
            RemoteOp::Get { id } => RemoteReply::Ok(
                self.info_local(&id)
                    .map(|i| json(&i))
                    .unwrap_or(serde_json::Value::Null),
            ),
            RemoteOp::List => {
                RemoteReply::Ok(serde_json::to_value(self.list_local()).unwrap_or_default())
            }
            // Only for a source that runs here: never passed on again.
            RemoteOp::Transfer {
                from,
                subscriber,
                to,
                claims,
            } => {
                if !self.registry.get(&from).is_some_and(|s| s.is_running()) {
                    let e = TransferError::NotFound(from);
                    return RemoteReply::Err {
                        code: e.code().into(),
                        message: e.to_string(),
                    };
                }
                match self.transfer(&from, &subscriber, &to, claims) {
                    Ok(done) => RemoteReply::Ok(serde_json::to_value(done).unwrap_or_default()),
                    Err(e) => RemoteReply::Err {
                        code: e.code().into(),
                        message: e.to_string(),
                    },
                }
            }
            RemoteOp::HandOver { id, from, epoch } => {
                match self.accept_hand_over(&id, &from, epoch) {
                    Ok(info) => RemoteReply::Ok(json(&info)),
                    Err((code, message)) => RemoteReply::Err { code, message },
                }
            }
            RemoteOp::Deliver {
                from,
                to,
                topic,
                data_b64,
            } => match self.receive(&from, &to, &topic, &data_b64) {
                Ok(n) => RemoteReply::Ok(serde_json::json!(n)),
                Err(message) => RemoteReply::Err {
                    code: "SHARD_MESSAGE_INVALID".into(),
                    message,
                },
            },
            RemoteOp::Input { id, input } => match self.receive_input(&id, &input) {
                Ok(()) => RemoteReply::Ok(serde_json::json!(true)),
                Err(e) => RemoteReply::Err {
                    code: e.code().into(),
                    message: e.to_string(),
                },
            },
            RemoteOp::TransferIn { id } => {
                // `accept` reads the row again and settles every status: a
                // repeated delivery of a row already `in` here succeeds.
                let t = match c.dir.transfer(&id) {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return RemoteReply::Err {
                            code: "SHARD_TRANSFER_REFUSED".into(),
                            message: format!("no transfer {id}"),
                        }
                    }
                    Err(e) => {
                        return RemoteReply::Err {
                            code: "SHARD_CLUSTER_ERROR".into(),
                            message: e,
                        }
                    }
                };
                match self.accept(&t) {
                    Ok(()) => RemoteReply::Ok(serde_json::Value::Bool(true)),
                    Err(e) => RemoteReply::Err {
                        code: e.code().into(),
                        message: e.to_string(),
                    },
                }
            }
        }
    }

    /// Where shard `id` runs, for routing a client that reached this machine.
    pub fn locate(&self, id: &str) -> pylon_realtime::ShardLocation {
        use pylon_realtime::ShardLocation;
        if self.registry.get(id).is_some_and(|s| s.is_running()) {
            return ShardLocation::Local;
        }
        let Some(c) = self.cluster.get() else {
            return ShardLocation::Unknown;
        };
        let Ok(Some(p)) = c.dir.placement(id) else {
            return ShardLocation::Unknown;
        };
        if p.machine_id == c.me.id {
            return ShardLocation::Unknown;
        }
        match c
            .live(&p.machine_id)
            .ok()
            .flatten()
            .filter(|m| m.epoch == p.epoch)
        {
            Some(m) => ShardLocation::Remote {
                machine_id: m.id,
                address: m.address,
                // fly-replay works only between Fly machines.
                fly_replay: c.me.fly_instance.as_ref().and(m.fly_instance),
            },
            None => ShardLocation::Unknown,
        }
    }

    /// Stop shards idle past their kind's limit, then remove stopped ones.
    fn sweep(&self) {
        self.retry_stranded();
        let now = Instant::now();
        let kinds: Vec<(String, String)> = self
            .kind_of
            .read()
            .unwrap()
            .iter()
            .map(|(id, k)| (id.clone(), k.clone()))
            .collect();
        let mut due: Vec<(String, Duration)> = Vec::new();
        {
            let mut idle = self.idle_since.lock().unwrap();
            for (id, kind) in &kinds {
                let Some(shard) = self.registry.get(id) else {
                    continue;
                };
                let limit = self.kinds[kind].limits.idle_shutdown;
                // A player moving out keeps it up until the move ends.
                if shard.subscriber_count() > 0
                    || limit.is_zero()
                    || self.moving_out(id)
                    || self.moving_in(id)
                {
                    idle.remove(id);
                    continue;
                }
                let since = *idle.entry(id.clone()).or_insert(now);
                if now.duration_since(since) >= limit {
                    due.push((id.clone(), limit));
                }
            }
        }
        // Stopped under the save lock, checked again: a transfer step holds
        // it, so a shard never stops between a step's check and its commit
        // (an arrival resets its idle time).
        for (id, limit) in due {
            let _save = self.cluster.get().map(|c| c.save_lock.lock().unwrap());
            let Some(shard) = self.registry.get(&id) else {
                continue;
            };
            let still_idle = self
                .idle_since
                .lock()
                .unwrap()
                .get(&id)
                .is_some_and(|since| since.elapsed() >= limit);
            if still_idle
                && shard.subscriber_count() == 0
                && !self.moving_out(&id)
                && !self.moving_in(&id)
            {
                tracing::info!("[shard {id}] stopping: no subscribers for {limit:?}");
                self.idle_stopped.lock().unwrap().insert(id.clone());
                shard.stop();
            }
        }
        // Under the create lock, so a shard created under a stopped id is
        // not swept with it.
        let _guard = self.create_lock.lock().unwrap();
        let before: HashMap<String, Arc<Shard<WasmSim>>> = self
            .registry
            .ids()
            .into_iter()
            .filter_map(|id| self.registry.get(&id).map(|s| (id, s)))
            .collect();
        if self.registry.sweep_finished() == 0 {
            return;
        }
        let mut kind_of = self.kind_of.write().unwrap();
        let mut idle = self.idle_since.lock().unwrap();
        // Held shards that ended: their writes, then their placements.
        let mut ended: Vec<(String, i64)> = Vec::new();
        // Shards that ended here, for the end hook once the locks are gone.
        let mut ended_events: Vec<ShardEnded> = Vec::new();
        for (id, shard) in before
            .iter()
            .filter(|(id, _)| self.registry.get(id).is_none())
        {
            let kind = kind_of.remove(id);
            let idle_stop = self.idle_stopped.lock().unwrap().remove(id);
            let reason = if idle_stop {
                "idle"
            } else if shard.with_state(|sim| sim.failure()).is_some() {
                "failed"
            } else {
                "finished"
            };
            // Without a cluster every removed shard ended here; in one, only
            // those `ended_here` finds (below).
            let mut ended_here = self.cluster.get().is_none();
            idle.remove(id);
            self.instances.lock().unwrap().remove(id);
            self.failures.lock().unwrap().remove(id);
            self.forget_groups(id);
            tracing::info!("[shard {id}] removed after it stopped");
            // It ended (finished, idle, or failed): forget its placement,
            // unless another machine runs it now.
            // `release` matches this machine, so a placement another
            // machine took over stays.
            // Only a held shard: one the fence or shutdown stopped keeps
            // its placement.
            if let Some(c) = self.cluster.get() {
                c.saved_at.lock().unwrap().remove(id);
                let held = c.owned.lock().unwrap().remove(id);
                let ends = held.filter(|&epoch| Self::ended_here(c, shard, epoch));
                if held.is_some() && ends.is_none() {
                    // Stopped by a lapsed lease: the fence no longer finds
                    // it in `owned`, so its writes are dropped here. No run
                    // of the id starts meanwhile (the create lock is held).
                    self.discard_writes(id);
                }
                let held = ends;
                // It ended (finished, failed, or idle with no move out): a
                // move out of it still open is finished by its target's
                // machine once the placement is gone.
                if let Some(epoch) = held {
                    ended.push((id.clone(), epoch));
                    ended_here = true;
                }
            }
            if let (true, Some(kind)) = (ended_here, kind) {
                ended_events.push(ShardEnded {
                    id: id.clone(),
                    kind,
                    reason,
                });
            }
        }
        // No shard starts under these ids until their placements are
        // released: a new run (same machine, same lease) cannot lose its
        // placement to the release below. The writes go out without the
        // create lock.
        self.ending
            .lock()
            .unwrap()
            .extend(ended.iter().map(|(id, _)| id.clone()));
        drop((kind_of, idle, _guard));
        // The end events go out after each shard's last writes, so an
        // onStop function reads its final state.
        let Some(c) = self.cluster.get() else {
            for event in &ended_events {
                self.flush_writes(data::Flush::Shard(&event.id));
            }
            self.notify_ended(ended_events);
            return;
        };
        for (id, _) in ended {
            self.end_placement(c, &id);
        }
        self.notify_ended(ended_events);
    }

    /// Whether this machine takes over orphan `id`: it is the id's home
    /// among `live`, and the id is not ending here (its release deletes
    /// any placement of the id on this machine, whichever machine the
    /// orphan came from).
    fn may_take_orphan(&self, c: &ClusterState, id: &str, live: &[Machine]) -> bool {
        home(id, live).map(|m| m.id.as_str()) == Some(c.me.id.as_str())
            && !self.ending.lock().unwrap().contains(id)
    }

    /// Whether a held shard that stopped ended here (finished, idle, or
    /// failed) under `epoch`, so its placement is released. A shard stops
    /// on its own when its lease lapses (its guest calls are refused)
    /// before the fence runs: that is not an ending, and it keeps its
    /// placement for the machine that takes it over.
    fn ended_here(c: &ClusterState, shard: &Shard<WasmSim>, epoch: i64) -> bool {
        let lapsed = shard
            .with_state(|sim| sim.failure())
            .is_some_and(|why| why == LEASE_LAPSED);
        let lease = c.lease.lock().unwrap();
        let in_force = lease.until.is_some_and(|until| Instant::now() < until);
        !shard.is_running() && !lapsed && in_force && epoch == lease.epoch
    }

    /// Write an ended shard's last fields, then release its placement and
    /// its reservation. The caller put `id` in `ending` first, so no run
    /// of it starts, and no hand-over or take-over places it here, until
    /// the release.
    fn end_placement(&self, c: &ClusterState, id: &str) {
        self.final_writes(id);
        let _guard = self.create_lock.lock().unwrap();
        // Any epoch of this machine: the lease can have lapsed and been
        // renewed meanwhile.
        if let Err(e) = c.dir.release_here(id, &c.me.id) {
            tracing::warn!("[shard {id}] could not release its placement: {e}");
        }
        self.ending.lock().unwrap().remove(id);
    }

    /// Write a stopped shard's last fields before its placement goes,
    /// while the placement still says it is ours (the flush's fence reads
    /// the placement), tried a few times. Fields still unwritten are
    /// dropped: a later run of the id must not write them.
    fn final_writes(&self, id: &str) {
        for attempt in 0..data::FINAL_WRITE_ATTEMPTS {
            if self.flush_writes(data::Flush::Shard(id)) == 0 {
                break;
            }
            if attempt + 1 == data::FINAL_WRITE_ATTEMPTS {
                tracing::error!(
                    "[shard {id}] its last entity writes failed; they are lost with its placement"
                );
                self.discard_writes(id);
            } else {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

impl pylon_realtime::DynShardRegistry for WasmShardHost {
    fn get(&self, id: &str) -> Option<Arc<dyn pylon_realtime::DynShard>> {
        pylon_realtime::DynShardRegistry::get(&self.registry, id)
    }

    fn ids(&self) -> Vec<String> {
        self.registry.ids()
    }

    fn len(&self) -> usize {
        self.registry.len()
    }

    fn kind(&self, id: &str) -> Option<String> {
        self.kind_of.read().unwrap().get(id).cloned()
    }

    fn failure(&self, id: &str) -> Option<String> {
        self.failures.lock().unwrap().get(id).and_then(Failure::get)
    }

    fn stop(&self, id: &str) -> bool {
        WasmShardHost::stop(self, id)
    }

    fn locate(&self, id: &str) -> pylon_realtime::ShardLocation {
        WasmShardHost::locate(self, id)
    }
}

/// Shard ids go in URLs and logs: 1 to 128 characters of letters, digits,
/// `-`, `_`, `.`, and `:`.
pub fn validate_shard_id(id: &str) -> Result<(), CreateError> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(CreateError::InvalidId(format!(
            "shard id \"{id}\" must be 1 to 128 characters of letters, digits, '-', '_', '.', ':'"
        )))
    }
}

/// Compile the shard kinds an app declares. `None` when it declares none.
pub fn load_manifest_shards(
    shards: &[pylon_kernel::ManifestShard],
    app_root: &std::path::Path,
) -> Result<Option<Arc<WasmShardHost>>, String> {
    if shards.is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let mut kinds = Vec::with_capacity(shards.len());
    for def in shards {
        let path = app_root.join(&def.wasm);
        let bytes = std::fs::read(&path).map_err(|e| {
            let hint = match &def.crate_dir {
                Some(_) => "run `pylon shards build`",
                None => {
                    "build the module, or set `crate` in shard({...}) so `pylon shards build` can"
                }
            };
            format!(
                "shard \"{}\": cannot read {}: {e}; {hint}",
                def.name,
                path.display()
            )
        })?;
        let (config, limits) = shard_settings(def);
        kinds.push(WasmShardKind::compile(&def.name, &bytes, config, limits)?);
    }
    tracing::info!(
        "[shards] compiled {} kind(s) in {:.0?}: {}",
        kinds.len(),
        started.elapsed(),
        kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(Some(WasmShardHost::new(kinds)))
}

/// The shard config and limits for one declared kind.
pub fn shard_settings(def: &pylon_kernel::ManifestShard) -> (ShardConfig, WasmLimits) {
    let base = ShardConfig::default();
    let input = def
        .input
        .clone()
        .unwrap_or(pylon_kernel::ManifestShardInput {
            rate_per_sec: None,
            burst: None,
            max_queued: None,
            max_per_tick: None,
        });
    let config = ShardConfig {
        tick_rate_hz: def.tick_rate,
        fixed_timestep: def.fixed_timestep,
        max_subscribers: def
            .max_subscribers
            .map_or(base.max_subscribers, |n| n as usize),
        // The host stops idle shards itself (see WasmShardHost::sweep), so an
        // event-driven shard, which does not tick while idle, stops too.
        idle_ticks_before_shutdown: 0,
        max_queued_inputs_per_subscriber: input
            .max_queued
            .map_or(base.max_queued_inputs_per_subscriber, |n| n as usize),
        max_inputs_per_subscriber_per_tick: input
            .max_per_tick
            .map_or(base.max_inputs_per_subscriber_per_tick, |n| n as usize),
        input_rate_per_subscriber: input
            .rate_per_sec
            .map_or(base.input_rate_per_subscriber, f64::from),
        input_burst_per_subscriber: input
            .burst
            .map_or(base.input_burst_per_subscriber, f64::from),
        snapshot_format: match def.codec {
            pylon_kernel::ManifestShardCodec::Json => SnapshotFormat::Json,
            pylon_kernel::ManifestShardCodec::Msgpack => SnapshotFormat::MessagePack,
        },
        ..base
    };
    let defaults = WasmLimits::default();
    let limits = WasmLimits {
        memory_bytes: def
            .memory_mb
            .map_or(defaults.memory_bytes, |mb| (mb as usize) << 20),
        budget: def
            .tick_budget_ms
            .map_or(defaults.budget, |ms| Duration::from_millis(ms.into())),
        max_instances: def
            .max_instances
            .map_or(defaults.max_instances, |n| n as usize),
        idle_shutdown: def
            .idle_shutdown_secs
            .map_or(defaults.idle_shutdown, |s| Duration::from_secs(s.into())),
        ..defaults
    };
    (config, limits)
}

/// Serve one `ctx.shards.*` call from a function.
pub fn handle_shard_op(
    host: &WasmShardHost,
    req: &pylon_functions::protocol::ShardOpMessage,
) -> Result<serde_json::Value, (String, String)> {
    let id = || {
        req.id.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| {
            (
                "INVALID_SHARD".to_string(),
                "shard id is required".to_string(),
            )
        })
    };
    let to_json = |info: &ShardInfo| serde_json::to_value(info).unwrap_or_default();
    match req.op.as_str() {
        "create" => {
            let kind = req.kind.as_deref().unwrap_or_default();
            let params = if req.params.is_null() {
                serde_json::json!({})
            } else {
                req.params.clone()
            };
            host.create_on(kind, id()?, &params, req.machine.as_deref())
                .map(|info| to_json(&info))
                .map_err(|e| (e.code().to_string(), e.to_string()))
        }
        "stop" => Ok(serde_json::json!(host.stop(id()?))),
        "get" => Ok(host
            .info(id()?)
            .map(|info| to_json(&info))
            .unwrap_or(serde_json::Value::Null)),
        "list" => Ok(serde_json::to_value(host.list()).unwrap_or_default()),
        "publish" => {
            let to = req.to.as_deref().ok_or_else(|| {
                (
                    "INVALID_SHARD".to_string(),
                    "the target (\"shard:<id>\", \"group:<name>\", or \"all\") is required"
                        .to_string(),
                )
            })?;
            let topic = req.topic.as_deref().unwrap_or_default();
            let data = serde_json::to_vec(&req.params).unwrap_or_default();
            host.publish(to, topic, &data)
                .map(|()| serde_json::json!(true))
                .map_err(|e| (e.code().to_string(), e.to_string()))
        }
        "send" => host
            .send_input(id()?, &req.params)
            .map(|()| serde_json::json!(true))
            .map_err(|e| (e.code().to_string(), e.to_string())),
        "transfer" => {
            let missing = |what: &str| ("INVALID_SHARD".to_string(), format!("{what} is required"));
            let subscriber = req
                .subscriber
                .as_deref()
                .ok_or_else(|| missing("subscriber"))?;
            let to = req
                .to
                .as_deref()
                .ok_or_else(|| missing("the target shard"))?;
            host.transfer(id()?, subscriber, to, req.claims.clone())
                .map(|done| serde_json::to_value(done).unwrap_or_default())
                .map_err(|e| (e.code().to_string(), e.to_string()))
        }
        other => Err((
            "INVALID_SHARD_OP".into(),
            format!("unknown shard op \"{other}\""),
        )),
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use pylon_storage::pg_datastore::PgPool;

    fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The whole fence on one machine, against Postgres: the lease lapses,
    /// the shard stops and keeps its placement and state through the sweep,
    /// and the machine takes it back under a new epoch from saved state.
    #[test]
    fn a_lapsed_shard_keeps_its_placement_and_comes_back_from_saved_state() {
        let Ok(url) = std::env::var("PYLON_TEST_PG_URL") else {
            eprintln!("skipping: PYLON_TEST_PG_URL not set");
            return;
        };
        let _serial = crate::shard_cluster::tests::DIRECTORY_TESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pool = PgPool::connect(&url, 4, Duration::from_secs(5)).expect("test Postgres pool");
        let dir = ShardDirectory::open_pg(Arc::clone(&pool)).expect("directory");
        let check = ShardDirectory::open_pg(pool).expect("directory");
        let kind = WasmShardKind::compile(
            "arena",
            include_bytes!("../../../examples/shard-arena/shards/arena.wasm"),
            ShardConfig {
                tick_rate_hz: 20,
                ..ShardConfig::default()
            },
            WasmLimits::default(),
        )
        .unwrap();
        let host = WasmShardHost::new(vec![kind]);
        let run = pylon_cluster::new_instance_id();
        let shard = format!("fence-{run}");
        host.attach_cluster(
            dir,
            MachineConfig {
                id: format!("m-{run}"),
                address: None,
                capacity: 10,
                fly_instance: None,
            },
        );
        let c = host.cluster.get().unwrap();
        wait_for("a lease", 10, || c.current_epoch().is_some());
        host.create_on(
            "arena",
            &shard,
            &serde_json::json!({ "width": 800, "height": 600 }),
            Some(&format!("m-{run}")),
        )
        .unwrap();
        let first = c.lease.lock().unwrap().epoch;
        host.save_one(c, &shard, first);

        let players = |shard: &Shard<WasmSim>| {
            String::from_utf8(shard.with_state(|sim| sim.save()).unwrap().unwrap()).unwrap()
        };
        let running = |id: &str| host.registry.get(id).filter(|s| s.is_running());

        // The guests' clock says the lease ended while the lease itself
        // was renewed (the order a late heartbeat reply produces). The
        // shard stops on its own; the sweep must not take that for an
        // ending, and the machine starts it again from saved state.
        let saved = r#"[{"id":"p1","x":1.0,"y":2.0,"tx":1.0,"ty":2.0,"hue":7}]"#;
        let machine = format!("m-{run}");
        assert!(check
            .save_state(&shard, &machine, first, saved.as_bytes())
            .unwrap());
        c.clock.set(None);
        wait_for("the shard to stop", 5, || running(&shard).is_none());
        c.clock.set(c.lease.lock().unwrap().until);
        std::thread::sleep(Duration::from_millis(2500));
        assert!(check.placement(&shard).unwrap().is_some(), "not released");
        wait_for("the shard back", 10, || running(&shard).is_some());
        assert!(players(&running(&shard).unwrap()).contains("\"p1\""));

        // The lease runs out (the directory stopped answering).
        let saved = r#"[{"id":"p2","x":3.0,"y":4.0,"tx":3.0,"ty":4.0,"hue":9}]"#;
        assert!(check
            .save_state(&shard, &machine, first, saved.as_bytes())
            .unwrap());
        c.lease.lock().unwrap().until = Some(Instant::now());
        wait_for("the fence", 5, || {
            !host.registry.get(&shard).is_some_and(|s| s.is_running())
        });
        assert_ne!(c.lease.lock().unwrap().epoch, first, "a new epoch");
        // Past a sweep: the placement and its state are still there.
        std::thread::sleep(Duration::from_millis(2500));
        let placed = check
            .placement(&shard)
            .unwrap()
            .expect("the placement stays");
        assert_eq!(placed.epoch, first);
        assert!(check
            .load_owned_state(&shard, &placed.machine_id, first)
            .unwrap()
            .expect("still ours")
            .is_some());

        // The old epoch goes silent; the machine takes the shard back, from
        // the state saved under the old epoch.
        wait_for("the shard back", 30, || running(&shard).is_some());
        let placed = check.placement(&shard).unwrap().unwrap();
        assert_eq!(placed.epoch, c.lease.lock().unwrap().epoch);
        let now = players(&running(&shard).unwrap());
        assert!(now.contains("\"p2\"") && !now.contains("\"p1\""), "{now}");

        assert!(host.stop(&shard));
        assert_eq!(check.placement(&shard).unwrap(), None);
        host.stop_all();
    }

    fn lease(until: Option<Instant>) -> Lease {
        Lease {
            epoch: 7,
            until,
            closed: false,
            fence_after: shard_cluster::FENCE_AFTER,
        }
    }

    #[test]
    fn a_lease_renews_from_the_send_time_and_never_after_it_lapsed() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let end = |sent: Instant| LeaseClock::floor(sent + shard_cluster::FENCE_AFTER);

        // First heartbeat of the epoch: the lease runs from the send time,
        // rounded down to the guests' clock.
        let mut l = lease(None);
        assert_eq!(l.renew(7, t0, t0 + s(1)), Some(end(t0)));
        // A later one extends it; an earlier-sent reply never shortens it.
        assert_eq!(l.renew(7, t0 + s(2), t0 + s(3)), Some(end(t0 + s(2))));
        assert_eq!(l.renew(7, t0 + s(1), t0 + s(4)), Some(end(t0 + s(2))));

        // A reply for another epoch authorizes nothing.
        assert_eq!(l.renew(8, t0 + s(4), t0 + s(4)), None);

        // A reply that arrives after its own lease would have ended.
        let mut l = lease(Some(t0 + s(10)));
        assert_eq!(l.renew(7, t0, t0 + s(6)), None);
        assert_eq!(l.until, Some(t0 + s(10)));

        // Once the lease has run out, even a fresh heartbeat of the same
        // epoch does not revive it: the fence must move to a new epoch.
        let mut l = lease(Some(end(t0)));
        assert_eq!(l.renew(7, t0 + s(5), t0 + s(6)), None);
        assert_eq!(l.until, Some(end(t0)));

        // The lease and the guests' clock expire together, to the
        // millisecond: no reply revives a lease the guests saw expire.
        let until = end(t0);
        let clock = LeaseClock::default();
        clock.set(Some(until));
        let mut l = lease(Some(until));
        for step in 0..3u64 {
            let now = until + Duration::from_micros(step * 400);
            assert!(clock_expired_at(&clock, now));
            assert_eq!(l.renew(7, now, now), None);
        }
    }

    fn clock_expired_at(clock: &LeaseClock, now: Instant) -> bool {
        LeaseClock::millis(now) >= clock.until_ms.load(Ordering::Acquire)
    }
}

/// What a machine does with an orphan it just took over, and what it logs.
#[derive(Debug, PartialEq, Eq)]
enum OrphanTakeover {
    Start(String),
    /// A placement that failed to start keeps its state and is not started
    /// again until it is stopped; the note says why and how to clear it.
    Skip(String),
}

fn orphan_takeover(orphan: &Placement, me: &str) -> OrphanTakeover {
    let id = &orphan.shard_id;
    if let Some(why) = &orphan.failed {
        return OrphanTakeover::Skip(format!(
            "[shard {id}] not started: it failed to start earlier ({why}). \
             Stop it (ctx.shards.stop or POST /api/shards/{id}/stop) to remove it, then create it again"
        ));
    }
    OrphanTakeover::Start(if orphan.machine_id == me {
        format!("[shard {id}] placed here under an earlier lease; starting it again")
    } else {
        format!(
            "[shard {id}] machine {} is dead; starting it here",
            orphan.machine_id
        )
    })
}

#[cfg(test)]
mod orphan_takeover_tests {
    use super::*;

    fn placement(machine: &str, failed: Option<&str>) -> Placement {
        Placement {
            shard_id: "combat-test".into(),
            kind: "match".into(),
            params: serde_json::json!({ "arena": true }),
            machine_id: machine.into(),
            pinned: false,
            failed: failed.map(str::to_string),
            epoch: 1,
        }
    }

    #[test]
    fn a_placement_that_failed_to_start_is_skipped_with_its_reason_and_the_fix() {
        let note = orphan_takeover(
            &placement("local:1", Some("shard init failed: unknown field `arena`")),
            "local:2",
        );
        let OrphanTakeover::Skip(note) = note else {
            panic!("a failed placement must not start: {note:?}")
        };
        assert!(note.contains("[shard combat-test] not started"));
        assert!(note.contains("unknown field `arena`"));
        assert!(note.contains("ctx.shards.stop"));
        assert!(!note.contains("starting it here"));
    }

    #[test]
    fn other_orphans_start_with_where_they_came_from() {
        assert_eq!(
            orphan_takeover(&placement("local:1", None), "local:2"),
            OrphanTakeover::Start(
                "[shard combat-test] machine local:1 is dead; starting it here".into()
            )
        );
        assert_eq!(
            orphan_takeover(&placement("local:2", None), "local:2"),
            OrphanTakeover::Start(
                "[shard combat-test] placed here under an earlier lease; starting it again".into()
            )
        );
    }
}
