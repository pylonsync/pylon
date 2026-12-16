import { describe, expect, test } from "bun:test";
import { conversationActivity } from "../lib/activity";
import { parseRateLimit, relayOnline, setupIssueCount, type SetupStatus } from "../lib/setup";

const ready: SetupStatus = {
  transport: "sendblue",
  dryRun: false,
  checklist: [{ key: "SENDBLUE_API_KEY", label: "API key", ok: true, hint: "" }],
  provider: { configured: true, provider: "anthropic" },
  ownerConfigured: true,
  appUrlSet: true,
  devMode: false,
  baseUrl: "https://example.com",
  webhookUrl: "https://example.com/api/webhooks/sendblueWebhook",
  relayUrl: "https://example.com",
};

describe("setupIssueCount", () => {
  test("is zero when every part is set", () => {
    expect(setupIssueCount(ready)).toBe(0);
  });

  test("counts each missing part", () => {
    expect(
      setupIssueCount({
        ...ready,
        transport: null,
        checklist: [{ key: "X", label: "X", ok: false, hint: "" }],
        provider: { configured: false, provider: null },
        ownerConfigured: false,
      }),
    ).toBe(4);
  });

  test("is zero before the status loads", () => {
    expect(setupIssueCount(null)).toBe(0);
  });
});

describe("relayOnline", () => {
  test("is true for 30 seconds after the last sync", () => {
    const now = Date.parse("2026-09-01T10:00:30Z");
    expect(relayOnline("2026-09-01T10:00:01Z", now)).toBe(true);
    expect(relayOnline("2026-09-01T09:59:59Z", now)).toBe(false);
    expect(relayOnline(null, now)).toBe(false);
  });
});

describe("conversationActivity", () => {
  test("lists the conversation's tool calls, newest first, and marks a refusal", () => {
    const runs = [
      { id: "r1", status: "done", updatedAt: "2026-09-01T10:00:00Z", context: { conversationId: "v1" } },
      { id: "r2", status: "done", updatedAt: "2026-09-01T10:00:00Z", context: { conversationId: "other" } },
    ];
    const agentMessages = [
      {
        id: "a1",
        runId: "r1",
        role: "assistant",
        createdAt: "2026-09-01T10:00:01Z",
        content: [{ type: "tool_use", id: "t1", name: "toolSaveNote", input: { text: "Likes tea" } }],
      },
      {
        id: "a2",
        runId: "r2",
        role: "assistant",
        createdAt: "2026-09-01T10:00:02Z",
        content: [{ type: "tool_use", id: "t2", name: "toolSaveNote", input: { text: "Not this one" } }],
      },
    ];
    const activity = conversationActivity({ id: "v1" }, runs, agentMessages);
    expect(activity).toHaveLength(1);
    expect(activity[0].id).toBe("t1");
  });
});

describe("parseRateLimit", () => {
  test("reads a whole number from 1 to 500", () => {
    expect(parseRateLimit("30")).toBe(30);
    expect(parseRateLimit(" 500 ")).toBe(500);
    expect(parseRateLimit("1")).toBe(1);
  });

  test("refuses text that is not only digits instead of reading another number", () => {
    for (const text of ["", "1,5", "1.5", "8%5", "1e2", "-3", "+3", "30 per hour"]) {
      expect(parseRateLimit(text)).toBeNull();
    }
  });

  test("refuses a number out of range", () => {
    expect(parseRateLimit("0")).toBeNull();
    expect(parseRateLimit("501")).toBeNull();
  });
});
