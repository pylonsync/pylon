#!/usr/bin/env bash
# smoke-wasm-shard.sh — examples/shard-arena end to end: shard logic in Rust,
# compiled to WebAssembly, run by the stock pylon binary.
#
#   tools/smoke-wasm-shard.sh [path/to/pylon]
#
# 1. `pylon shards build` compiles the example's crate to shards/arena.wasm.
# 2. `pylon start app.ts` boots from source; packages/react's
#    shard-wasm.e2e.test.ts joins as two guests over /shard on the main port,
#    moves, gets a rejection, and has a stolen ticket refused. The C#
#    client's live tests (packages/csharp) run when `dotnet` is installed,
#    over WebSockets and over WebTransport through the native plugin (2%
#    packet loss included), and at the end its live queries run against
#    examples/todo-app.
#    packages/realtime's shard-data.e2e.test.ts has the zone load a
#    character, grant an item through a mutation once per key, write x
#    back, and take a GM's heal after a commit, on SQLite.
# 3. `pylon bench shard` runs 50 bots through the app's join function and
#    must connect all of them and see their inputs acked.
# 4. `pylon build` writes an artifact with the module in it; `pylon start
#    <dir>` boots it and the same test runs again.
# 5. examples/world3d: its island shard is built and booted, and
#    packages/realtime's world3d.e2e.test.ts plays two players on
#    connectShardGame (moves, interpolation, prediction, hits, a leave).
#
# Needs Rust with the wasm32-unknown-unknown target, and `bun install` at the
# repo root. PYLON_SMOKE_KEEP=1 keeps the temp directory.

set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"
PYLON="${1:-$ROOT/target/debug/pylon}"
[[ -x "$PYLON" || -x "$PYLON.exe" ]] || {
	echo "::error::no pylon binary at $PYLON (cargo build -p pylon-cli first)" >&2
	exit 1
}
PYLON="$(cd "$(dirname "$PYLON")" && pwd)/$(basename "$PYLON")"
APP="$ROOT/examples/shard-arena"
WORLD="$ROOT/examples/world3d"
PORT="${PYLON_SMOKE_PORT:-4793}"
TMP="$(mktemp -d -t pylon-wasm-shard.XXXXXX)"
ADMIN_TOKEN="wasm-shard-smoke-admin-0123456789"
SERVER_PID=""
cleanup() {
	[[ -n "$SERVER_PID" ]] && kill "$SERVER_PID" 2>/dev/null || true
	# Keep the committed modules: a local toolchain's build differs byte for byte.
	[[ -f "$TMP/arena.wasm.committed" ]] && cp "$TMP/arena.wasm.committed" "$APP/shards/arena.wasm"
	[[ -f "$TMP/island.wasm.committed" ]] && cp "$TMP/island.wasm.committed" "$WORLD/shards/island.wasm"
	if [[ -n "${PYLON_SMOKE_KEEP:-}" ]]; then
		echo "kept $TMP"
	else
		rm -rf "$TMP"
	fi
}
trap cleanup EXIT

# Start `pylon start <target>` in <dir> and wait for /health.
serve() {
	local dir="$1" target="$2" log="$3"
	(cd "$dir" && PYLON_DB_PATH="$TMP/$log.db" PYLON_CORS_ORIGIN="http://localhost:$PORT" \
		PYLON_ADMIN_TOKEN="$ADMIN_TOKEN" \
		PYLON_SHARD_WS_MAX_PER_IP=0 PYLON_SHARD_SAVE_SECS=1 \
		PYLON_WEBTRANSPORT_PORT="$((PORT + 10))" \
		exec "$PYLON" start "$target" --port "$PORT") >>"$TMP/$log.log" 2>&1 &
	SERVER_PID=$!
	for _ in $(seq 1 120); do
		if curl -sf "http://localhost:$PORT/health" >/dev/null; then
			return 0
		fi
		if ! kill -0 "$SERVER_PID" 2>/dev/null; then break; fi
		sleep 0.5
	done
	cat "$TMP/$log.log" >&2
	echo "::error::pylon start $target did not come up" >&2
	exit 1
}

stop() {
	kill "$SERVER_PID" 2>/dev/null || true
	wait "$SERVER_PID" 2>/dev/null || true
	SERVER_PID=""
}

e2e() {
	(cd "$ROOT/packages/react" && PYLON_WASM_SHARD_E2E="localhost:$PORT" bun test src/shard-wasm.e2e.test.ts)
}

echo "→ pylon shards build"
cp "$APP/shards/arena.wasm" "$TMP/arena.wasm.committed"
(cd "$APP" && "$PYLON" shards build)
[[ -s "$APP/shards/arena.wasm" ]] || {
	echo "::error::pylon shards build wrote no shards/arena.wasm" >&2
	exit 1
}

echo "→ pylon start app.ts"
serve "$APP" app.ts source
# Every kind the app declares compiles.
KINDS="$(jq '.shards | length' "$APP/pylon.manifest.json")"
grep -q "compiled $KINDS kind(s)" "$TMP/source.log" || {
	cat "$TMP/source.log" >&2
	echo "::error::the server did not compile the app's $KINDS shard kinds" >&2
	exit 1
}
e2e
echo "→ the C# client: a guest joins the arena and moves, frontier entities replicate, a zone transfer, WebTransport"
if command -v dotnet >/dev/null 2>&1; then
	(cd "$ROOT/packages/csharp" && PYLON_TEST_URL="http://localhost:$PORT" PYLON_REQUIRE_PLUGIN=1 \
		dotnet test "Tests~/Pylon.Tests" --filter "FullyQualifiedName~LiveArena|FullyQualifiedName~LiveWebTransport|FullyQualifiedName~NativePlugin")
elif [[ -n "${PYLON_SMOKE_REQUIRE_DOTNET:-}" ]]; then
	echo "::error::dotnet is not installed" >&2
	exit 1
else
	echo "  skipped: dotnet is not installed"
fi
echo "→ data on SQLite: a zone loads, grants once, writes, takes a heal after a commit"
(cd "$ROOT/packages/realtime" && PYLON_SHARD_DATA_E2E="localhost:$PORT" \
	PYLON_SHARD_ADMIN_TOKEN="$ADMIN_TOKEN" bun test src/shard-data.e2e.test.ts)

echo "→ pylon bench shard (50 bots)"
(cd "$APP" && "$PYLON" bench shard --url "http://localhost:$PORT" --join joinArena \
	--bots 50 --duration 5 --ramp 1 --rate 10 --input '"join"' \
	--input '{"move_to":{"x":"$rand:0:800","y":"$rand:0:500"}}' --json) >"$TMP/bench.json" || {
	cat "$TMP/bench.json" >&2
	exit 1
}
node -e '
const r = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
const fail = (m) => { console.error("::error::" + m + "\n" + JSON.stringify(r, null, 2)); process.exit(1); };
if (r.connected !== 50) fail(`${r.connected} of 50 bots connected`);
if (r.dropped !== 0) fail(`${r.dropped} bots dropped before the end`);
if (r.bots_acked !== 50) fail(`only ${r.bots_acked} of 50 bots got an ack`);
if (r.decode_errors !== 0) fail(`${r.decode_errors} frames did not decode`);
if (!(r.tick_rate_hz.p50 > 15)) fail(`bots saw ${r.tick_rate_hz.p50} Hz`);
console.log(`  50 bots: ${r.tick_rate_hz.p50} Hz, ack p99 ${r.ack_latency_ms.p99} ms`);
' "$TMP/bench.json"

echo "→ restart on SQLite: a zone's state survives a graceful stop and a crash"
restart_e2e() {
	(cd "$ROOT/packages/realtime" && PYLON_SHARD_RESTART_E2E="localhost:$PORT" \
		PYLON_SHARD_ADMIN_TOKEN="$ADMIN_TOKEN" PYLON_SHARD_RESTART_FILE="$TMP/restart.json" \
		PYLON_SHARD_RESTART_STEP="$1" PYLON_SHARD_RESTART_HP="$2" \
		bun test src/shard-restart.e2e.test.ts)
}
restart_e2e heal 107
# SIGTERM: the server saves its shards as it stops.
stop
serve "$APP" app.ts source
restart_e2e check 107
restart_e2e heal 114
# A periodic save (every second here), then a crash: no save at the end.
sleep 3
kill -9 "$SERVER_PID"
wait "$SERVER_PID" 2>/dev/null || true
serve "$APP" app.ts source
restart_e2e check 114
stop

echo "→ pylon build"
(cd "$APP" && "$PYLON" build --out "$TMP/dist" >"$TMP/build.log" 2>&1) || {
	cat "$TMP/build.log" >&2
	exit 1
}
[[ -s "$TMP/dist/shards/arena.wasm" ]] || {
	echo "::error::the artifact has no shards/arena.wasm" >&2
	exit 1
}

echo "→ pylon start <artifact>"
serve "$TMP" "$TMP/dist" artifact
e2e
stop

echo "→ world3d: pylon shards build, pylon start app.ts"
cp "$WORLD/shards/island.wasm" "$TMP/island.wasm.committed"
(cd "$WORLD" && "$PYLON" shards build)
serve "$WORLD" app.ts world3d
(cd "$ROOT/packages/realtime" && PYLON_WORLD3D_E2E="localhost:$PORT" bun test src/world3d.e2e.test.ts) || {
	cat "$TMP/world3d.log" >&2
	exit 1
}
stop

echo "→ the C# client's live queries: examples/todo-app (Todo rows readable only by their owner)"
if command -v dotnet >/dev/null 2>&1; then
	serve "$ROOT/examples/todo-app" app.ts todo
	(cd "$ROOT/packages/csharp" && PYLON_SYNC_TEST_URL="http://localhost:$PORT" \
		dotnet test "Tests~/Pylon.Tests" --filter "FullyQualifiedName~LiveQueryLive")
	stop
elif [[ -n "${PYLON_SMOKE_REQUIRE_DOTNET:-}" ]]; then
	echo "::error::dotnet is not installed" >&2
	exit 1
else
	echo "  skipped: dotnet is not installed"
fi

echo
echo "✓ WebAssembly shards run from source and from a pylon build artifact"
