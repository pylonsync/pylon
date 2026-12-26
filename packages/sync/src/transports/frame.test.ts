import { expect, test } from "bun:test";
import { parseLiveFrame } from "./frame";

test("a whole change parses as a change", () => {
  const frame = parseLiveFrame(
    JSON.stringify({ seq: 3, entity: "Todo", row_id: "t1", kind: "update", data: {} }),
  );
  expect(frame.kind).toBe("change");
});

test("a typed message parses as a message", () => {
  expect(parseLiveFrame(JSON.stringify({ type: "presence", entity: "Todo" })).kind).toBe("message");
  expect(parseLiveFrame(JSON.stringify({ type: "sync-ready" })).kind).toBe("message");
  expect(parseLiveFrame(JSON.stringify({ type: "sync-ready", ordered: 1 })).kind).toBe("message");
});

test("a peer frame with the fields of a change stays a message", () => {
  for (const type of ["presence", "topic", "row-revoked"]) {
    const frame = { type, seq: 3, entity: "Todo", row_id: "t1", kind: "delete", data: {} };
    expect(parseLiveFrame(JSON.stringify(frame)).kind).toBe("message");
  }
});

test("a change with a kind the replica cannot apply is malformed", () => {
  const frame = parseLiveFrame(
    JSON.stringify({ seq: 3, entity: "Todo", row_id: "t1", kind: "upsert", data: {} }),
  );
  expect(frame.kind).toBe("malformed");
});

test("a typed change missing a field is malformed", () => {
  expect(parseLiveFrame(JSON.stringify({ type: "change", seq: 3, entity: "Todo" })).kind).toBe("malformed");
  expect(parseLiveFrame(JSON.stringify({ type: "change", seq: 3, row_id: "t1", kind: "insert" })).kind).toBe("malformed");
});

test("text that is not an object is malformed", () => {
  expect(parseLiveFrame("{\"seq\":3,").kind).toBe("malformed");
  expect(parseLiveFrame("[1]").kind).toBe("malformed");
  expect(parseLiveFrame(JSON.stringify({ seq: 3 })).kind).toBe("malformed");
});
