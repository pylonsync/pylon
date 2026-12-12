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
| 1 | In [the TypeScript engine](../packages/sync/src/index.ts), the final page advanced the cursor before a separate cleanup removed absent rows. A failed delete left the saved cursor at 9 instead of 4. The IndexedDB test recorded 7 instead of 3. | A deleted row can return after restart. This change includes deletes in the final batch. An adapter that writes one row at a time saves the cursor last. |
| 1 | [React Native](../packages/react-native/src/replica-persistence.ts) saved the replica. Only IndexedDB had a queue in `SyncEngine.start`. The restart test recovered zero of one pending insert. | The app could lose work after reporting it as queued. This change stores pending and failed row writes separately. It waits for local storage before it reports an offline write as queued. |
| 1 | [The Swift pull loop](../packages/swift/Sources/PylonSync/SyncEngine.swift) required a higher sequence for every row. The [router](../crates/router/src/routes/sync.rs) assigns the snapshot sequence to all rows. Both rows were absent in a two-page test at sequence zero. | A populated database with a new log can look empty. This change accepts zero on explicit cold snapshot pages. The live event filter stays strict. |
| 1 | [Function mutations](../crates/runtime/src/datastore.rs) call `publish_committed` after commit. [ChangeLogPersister](../crates/runtime/src/change_log_persister.rs) can drop an event when its channel fills. | A committed row can lack a replay record. [Gap checks](../crates/sync/src/lib.rs) can force a new snapshot when they detect missing history. Recovery can cost a full download. The production transaction still needs work. |
| 1 | [The Postgres path](../crates/runtime/src/datastore.rs) uses `persist_pending_schedules_in_tx`. SQLite calls `flush_pending_schedules` after commit. [JobQueue](../crates/runtime/src/jobs.rs) requires Postgres for transactional enqueue. | A crash can leave the SQLite row without its requested job. Commit the job request in the application database. Treat job execution as a separate retryable step. |
| 2 | [Sync push](../crates/router/src/routes/sync.rs) claims operation IDs in a [bounded process-local tracker](../crates/sync/src/lib.rs). [Keyed function calls](../crates/runtime/src/fn_calls.rs) already have a durable result table. | The tracker alone cannot guarantee replay across a restart or two servers. Use the stored result pattern for externally retried commands. |
| 2 | [The SDK](../packages/sdk/src/index.ts) enables replication by default. [Snapshot requests](../crates/router/src/routes/sync.rs) scan replicated entities. The SDK already supports a scope and a limit. | Adding a history table can increase every cold start. Require an explicit working set in the next manifest version. Keep the current default for existing apps. |
| 2 | [The starter](../packages/create-pylon/bin/create-pylon.js) selected `barebones`. The README described `saas`. The list logged a rejected insert and did not handle a rejected delete. | The first run contradicted the instructions. The README now identifies both choices. The list shows queued writes and failed writes. |

The last five findings come from code inspection and the scaffold check.
No production incident count follows from them.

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
A sequence allocated before commit can let a later transaction finish first.
The head lock prevents that inversion. It also serializes the end of every
write for an app. Measure lock wait under concurrent writes before adoption.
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
2. **Server.** Add the new log beside the old log in both databases.
   Run the same command suite through entity, sync, function and batch paths.
   Stop the process before commit, after commit and before notification.
   Check that every committed command has exactly one effect and one replayable
   group. Check that a rollback leaves no receipt, job or event.
3. **Compare.** Replay into a separate replica without notifying users or
   executing jobs twice. Compare projected rows, deletes and receipt results
   after each test run. Measure p95 commit time, lock wait, bytes per cold
   start, retry count, and time to convergence on identical workloads.
   Require zero mismatches. Agree on latency and storage budgets before cutover.
4. **Cut over by app.** Change the log generation and force one fresh snapshot.
   Keep the previous reader until the rollback window closes. On rollback,
   change generation again and rebuild from committed rows. Never translate
   a cursor by copying its number across logs. Retain receipts and pending jobs.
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
