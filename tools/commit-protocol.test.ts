// Executable design for one counter and one writer identity. This test
// exercises real database transactions. It does not call the Pylon server.
import { SQL } from "bun";
import { expect, test } from "bun:test";
import { mkdtempSync, rmdirSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

async function exercise(url: string, concurrent: boolean) {
  // Each run owns its tables, even on a shared test database.
  const prefix = "commit_" + crypto.randomUUID().replaceAll("-", "");
  const counter = prefix + "_counter";
  const head = prefix + "_head";
  const log = prefix + "_log";
  const receipts = prefix + "_receipts";
  let db = new SQL(url);

  async function increment(op: string, amount: number, failBeforeCommit = false) {
    return db.begin(async (tx) => {
      // Claim this operation. A concurrent retry waits for the outcome.
      const claim = await tx`INSERT INTO ${tx(receipts)} (op, amount)
        VALUES (${op}, ${amount}) ON CONFLICT (op) DO NOTHING RETURNING op`;
      if (!claim.length) {
        const [prior] = await tx`SELECT amount, result FROM ${tx(receipts)} WHERE op = ${op}`;
        if (prior.amount !== amount) throw new Error("operation changed");
        return prior.result;
      }
      const [row] = await tx`UPDATE ${tx(counter)} SET value = value + ${amount} RETURNING value`;
      await tx`UPDATE ${tx(receipts)} SET result = ${row.value} WHERE op = ${op}`;

      // Allocate at the end of the transaction. The database holds the
      // head lock until commit. A later writer cannot publish past a gap.
      const [next] = await tx`UPDATE ${tx(head)} SET seq = seq + 1 RETURNING seq`;
      await tx`INSERT INTO ${tx(log)} (seq, op, value) VALUES (${next.seq}, ${op}, ${row.value})`;
      if (failBeforeCommit) throw new Error("injected rollback");
      return row.value;
    });
  }

  try {
    await db`CREATE TABLE ${db(counter)} (value INTEGER NOT NULL)`;
    await db`CREATE TABLE ${db(head)} (seq INTEGER NOT NULL)`;
    await db`CREATE TABLE ${db(log)} (seq INTEGER PRIMARY KEY, op TEXT NOT NULL, value INTEGER NOT NULL)`;
    await db`CREATE TABLE ${db(receipts)} (op TEXT PRIMARY KEY, amount INTEGER NOT NULL, result INTEGER)`;
    await db`INSERT INTO ${db(counter)} VALUES (0)`;
    await db`INSERT INTO ${db(head)} VALUES (0)`;

    await expect(increment("a", 2, true)).rejects.toThrow("injected rollback");
    expect(await increment("a", 2)).toBe(2);
    // Lose the reply and every notification. A new connection has only SQL.
    await db.close();
    db = new SQL(url);
    expect(await increment("a", 2)).toBe(2);
    await expect(increment("a", 8)).rejects.toThrow("operation changed");
    const results = concurrent
      ? await Promise.all([increment("b", 3), increment("b", 3)])
      : [await increment("b", 3), await increment("b", 3)];
    expect(results).toEqual([5, 5]);
    const events = await db`SELECT seq, op, value FROM ${db(log)} WHERE seq > 0 ORDER BY seq`;
    expect([...events]).toEqual([
      { seq: 1, op: "a", value: 2 },
      { seq: 2, op: "b", value: 5 },
    ]);
    expect((await db`SELECT value FROM ${db(counter)}`)[0].value).toBe(5);
    expect((await db`SELECT seq FROM ${db(head)}`)[0].seq).toBe(2);
  } finally {
    try {
      for (const table of [log, receipts, head, counter]) {
        await db`DROP TABLE IF EXISTS ${db(table)}`;
      }
    } finally {
      await db.close();
    }
  }
}

test("SQLite commits state, receipt and replay together", async () => {
  const dir = mkdtempSync(join(tmpdir(), "pylon-commit-"));
  const file = join(dir, "test.db");
  try {
    await exercise("sqlite://" + file, false);
  } finally {
    unlinkSync(file);
    rmdirSync(dir);
  }
});

const pg = process.env.PYLON_TEST_PG_URL;
test.skipIf(!pg)("Postgres commits state, receipt and replay together", async () => {
  await exercise(pg!, true);
});
