import { describe, expect, test } from "bun:test";
import { validateArgs } from "@pylonsync/functions";
import createRequest from "../functions/createRequest";
import editRequest from "../functions/editRequest";

// The request form sends null for empty details and an empty amount. An edit
// sends null to clear one of them.
describe("request arguments", () => {
  test("a new request with no details and no amount is valid", () => {
    const sent = { title: "Laptop", details: null, amountCents: null, category: "equipment" };
    expect(validateArgs(sent, createRequest.args!)).toEqual({ valid: true, errors: [] });
  });

  test("an edit can clear the details and the amount", () => {
    const sent = { requestId: "r1", details: null, amountCents: null };
    expect(validateArgs(sent, editRequest.args!)).toEqual({ valid: true, errors: [] });
  });

  test("an edit cannot clear the title or the category", () => {
    expect(validateArgs({ requestId: "r1", title: null }, editRequest.args!).valid).toBe(false);
    expect(validateArgs({ requestId: "r1", category: null }, editRequest.args!).valid).toBe(false);
  });
});
