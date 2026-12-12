# Pylon architecture review

**Decision proposed for review.** Build Pylon around one reliable operation.
A user can edit a private row offline, close the app, and see the correct
result on another device. Both devices must show a rejection if it affects
their view. A retry must have one effect.

I used `68a293393` as the baseline. This review covers project creation,
row writes, replication, restart, and the client experience. It does not
measure customer demand, production incident rates, or author intent.
The product priority above is a design assumption. A workload that needs
only server reads would justify a smaller product.

## What fails today

The evidence below distinguishes reproduced failures from risks found by
reading the implementation. Priorities reflect the possible effect on a
user. They do not estimate frequency.

| Priority | Baseline evidence | Consequence and action |
| --- | --- | --- |
| 1 | [Function mutations](../crates/runtime/src/datastore.rs) call `publish_committed` after commit. [ChangeLogPersister](../crates/runtime/src/change_log_persister.rs) can drop an event when its channel fills. | A committed row can lack a replay record. [Gap checks](../crates/sync/src/lib.rs) can force a new snapshot when they detect missing history. Recovery can cost a full download. The production transaction still needs work. |
| 1 | The [Postgres sequence provider](../crates/runtime/src/server/cluster_wiring.rs) initializes a local counter at startup. Successful database allocations leave that counter unchanged. | A failed allocation can reuse a position on one server. A client can miss a committed row. Remove the fallback and roll back the write if allocation fails. |
| 1 | In [the TypeScript engine](../packages/sync/src/index.ts), the final page advanced the cursor before a separate cleanup removed absent rows. A failed delete left the saved cursor at 9 instead of 4. The IndexedDB test recorded 7 instead of 3. | A deleted row can return after restart. This change includes deletes in the final batch. An adapter that writes one row at a time saves the cursor last. |
| 1 | [React Native](../packages/react-native/src/replica-persistence.ts) saved the replica. Only IndexedDB had a queue in `SyncEngine.start`. The restart test recovered zero of one pending insert. | The app could lose work after reporting it as queued. This change stores pending and failed row writes separately. It waits for local storage before it reports an offline write as queued. |
| 1 | [The Swift pull loop](../packages/swift/Sources/PylonSync/SyncEngine.swift) required a higher sequence for every row. The [router](../crates/router/src/routes/sync.rs) assigns the snapshot sequence to all rows. Both rows were absent in a two-page test at sequence zero. | A populated database with a new log can look empty. This change accepts zero on explicit cold snapshot pages. The live event filter stays strict. |
| 1 | [The Postgres path](../crates/runtime/src/datastore.rs) uses `persist_pending_schedules_in_tx`. SQLite calls `flush_pending_schedules` after commit. [JobQueue](../crates/runtime/src/jobs.rs) requires Postgres for transactional enqueue. | A crash can leave the SQLite row without its requested job. Commit the job request in the application database. Treat job execution as a separate retryable step. |
| 2 | [Sync push](../crates/router/src/routes/sync.rs) claims operation IDs in a [bounded process-local tracker](../crates/sync/src/lib.rs). [Keyed function calls](../crates/runtime/src/fn_calls.rs) already have a durable result table. | The tracker alone cannot guarantee replay across a restart or two servers. Use the stored result pattern for externally retried commands. |
| 2 | [The SDK](../packages/sdk/src/index.ts) enables replication by default. [Snapshot requests](../crates/router/src/routes/sync.rs) scan replicated entities. The SDK already supports a scope and a limit. | Adding a history table can increase every cold start. Measure the cost before changing the default. The subscription policy is a separate product decision. |
| 2 | [The starter](../packages/create-pylon/bin/create-pylon.js) selected `barebones`. The README described `saas`. The list logged a rejected insert and did not handle a rejected delete. | The first run contradicted the instructions. The README now identifies both choices. The list shows queued writes and failed writes. |

### How replay fails

I tested one local Pylon 0.22.88 server with a disposable Postgres database.
After two inserts, I set the maximum of `pylon_change_seq` to 2 to force an
allocation error. The next insert returned HTTP 201. A snapshot contained
all three rows. A pull from 2 returned no changes. After I removed the limit,
a fourth insert reached the client at 3. The third row still had no log entry.
The [log writer](../crates/runtime/src/lib.rs) ignores duplicate positions.
This experiment tests failure handling. It does not measure failure rates.

For function writes, [append_all](../crates/sync/src/lib.rs) assigns positions
after commit while it holds the local log lock. That lock protects publication
in one process. It cannot order events across servers. In a direct log test,
a pull from 1 returned 3. After I delivered 2, a pull from 3 returned nothing.
A pull from 1 then returned both events. This test simulated peer delivery.
It did not run two server processes.

I identified the full channel, job scheduling and push retry risks by reading
the code. A full channel can lose a durable replay record even if live delivery
succeeds. I did not measure production exposure.

## Greenfield design

Use one deployable application with a relational database. Keep the
TypeScript authoring interface, a Rust transaction coordinator, and a
replaceable function host. The database owns durable state. A worker can
stop without losing a committed change. Run the worker in the same process
until queue lag or fault isolation warrants a separate process.

| Choice | Recovery after failure | Cost for a small installation | Decision |
| --- | --- | --- | --- |
| Write rows and publish from memory | Requires gap detection and repair | Low write overhead | Use only for replaceable signals such as presence. |
| Transactional change log in the app database | Replay committed changes by position | One database and extra writes | Use for row data, receipts and job requests. |
| External event log as the primary store | Rebuild views from events | Operate a broker, projections and migrations | Reconsider if measured write contention exceeds the database budget. |

### Write once and replay the result

1. Compile the schema, policy expressions, constraints, and function signatures into one versioned manifest. Generate client types and capability checks from it.
2. Route HTTP writes, sync pushes and function database operations through one transaction interface. Keep the caller and the granted authority explicit. Apply validation and field rules in one place. Retain the distinct authority of trusted functions.
3. Claim a receipt by app, account, tenant and operation ID. Store a digest of the command. Reject reuse with different input. For the same input, check current access before returning a saved result.
4. Write the rows, receipt, job requests and change records in one transaction. Lock a per-app sequence row near commit. Assign a contiguous range to the transaction. Preserve the group boundary in replay. A failed commit must roll back the range.
5. Return the result after commit. Use sockets and the cluster bus to wake readers. Each reader resumes from the durable log. A job worker claims work with a lease. Give external services a stable retry key where they support one.

A cursor marks the last complete group the client can recover.
Calling Postgres `nextval` inside a transaction still lets a later transaction
finish first. Hold the lock on the sequence row through commit.
This serializes the end of each write for an app.
Measure lock wait under concurrent writes before adoption.
Check the durable log for missing records before applying access rules.
The [pull route](../crates/router/src/routes/sync.rs) can hide events from the
caller. Return the last position that the server scanned safely. A client
cannot infer loss from gaps between visible events.

Keep receipts for the supported retry period independently of log retention.
Reject expired requests that cannot be verified. Do not silently replay them.

[The executable model](../tools/commit-protocol.test.ts) uses one counter,
one identity and one operation per transaction. It checks rollback, reconnect
without a notification, repeat delivery and key reuse with different input.
It also runs concurrent duplicate requests on Postgres. It does not exercise
the Rust runtime, multiple independent writers, access rules or job delivery.

### Make recovery a client contract

Keep the last confirmed rows, pending edits and sync position separate.
Derive the visible row by applying pending edits in order. Preserve an edit
until the server accepts it or the user dismisses a failure.
Use a base version for concurrent updates. If another writer changed the
same field, show both values and let the user keep or replace the edit.

Start a snapshot with a fixed log position and an explicit set of tables.
Keep the old view while pages arrive. On the last page, remove missing
rows from covered tables and save the position. Replay later commits.
Restart the snapshot if its log history expires. Filter every read and
replay for the current caller. An account change clears the old view and
its queue before the new account can submit work.

For new projects, generate a bounded subscription for each screen.
Fetch archives on demand. Use collaborative text merging only for fields
that need concurrent editing. Keep server rendering, billing, media,
and multiplayer features optional. A starter should demonstrate one edit
across two tabs before it asks for deployment credentials.

## Migration and release gates

1. **Clients.** Keep the current wire protocol. Run the restart tests below.
   Check force-quit, storage exhaustion and account changes on iOS and Android.
   Measure queue size and save time. The React Native adapter rewrites a JSON
   array. Move large queues to a transactional device store before claiming
   unbounded offline capacity.
2. **Server.** Repair the current write path in place. Use the existing
   change log. Commit the position and event with the data on both databases.
   Read the durable log on each server. Remove the local sequence fallback.
   The [SQLite job store](../crates/runtime/src/server.rs) uses a separate file.
   Save the job request in the app transaction. Use a stable job ID to prevent
   duplicate delivery to the queue. Commit sync receipts with their effects.
3. **Runtime tests.** Exercise entity, sync, function and batch writes in Rust
   on SQLite and Postgres. Stop the process before commit, after commit and
   before notification. Check recovery after restart. Check that a rollback
   leaves no receipt, job or event. Force allocation failure and delayed peer
   delivery. Retry on a second server. Check that policy filters can hide
   events without blocking the cursor. Measure commit time and lock wait.
4. **Upgrade.** Stop old writers before enabling the new write path. Check
   existing cursors and retained history. If continuity is uncertain, require
   a fresh snapshot and preserve pending edits. A snapshot can repair the row
   view. It cannot recover lost jobs or reconstruct missing receipts.
5. **Expand deployment support.** Require each target to pass the same
   recovery suite before advertising parity. Keep Workers experimental while
   [the adapter limitations](../crates/workers/README.md) remain.

## Reproduce the checks

Run from the repository root after installing workspace dependencies.
Set `PYLON_TEST_PG_URL` to a disposable Postgres database for the second
database test. Without it, Bun skips that test.

```sh
bun run check
(cd packages/sync && bun test)
(cd packages/react-native && bun test)
(cd packages/react && bun test)
(cd packages/swift && swift test)
(cd packages/create-pylon && node --test test/scaffold.test.mjs)
bun test tools/commit-protocol.test.ts
node tools/check-agent-docs.mjs
```

The React Native tests simulate AsyncStorage. The Swift tests use a mock
HTTP transport for the sequence-zero case. The database model uses a file
for SQLite and a live Postgres connection. The browser check used the
default starter, the local sync source and CLI 0.22.88. Inserts and deletes
propagated between two tabs. An offline insert showed one pending change.
Both tabs displayed the item after reconnect.
