// Concurrent guestSession() calls each minted their own guest, so a device
// could end up with two identities and the later token overwrote the first.

import { afterEach, beforeEach, describe, expect, mock, test } from "bun:test";

const stored = new Map<string, string>();

mock.module("@pylonsync/react", () => ({
  db: { sync: { notifySessionChanged: async () => {} } },
  getBaseUrl: () => "http://test.invalid",
  getReactStorage: () => ({
    get: (k: string) => stored.get(k) ?? null,
    set: (k: string, v: string) => void stored.set(k, v),
    remove: (k: string) => void stored.delete(k),
  }),
  storageKey: (k: string) => `pylon:test:${k}`,
}));

const {
  AuthError,
  confirmEmailChange,
  enrollTotp,
  guestSession,
  requestEmailChange,
  unlinkAccount,
} = await import("./auth");

const realFetch = globalThis.fetch;
let guestRequests = 0;

beforeEach(() => {
  stored.clear();
  guestRequests = 0;
  globalThis.fetch = (async (url: string) => {
    if (String(url).endsWith("/api/auth/guest")) {
      guestRequests += 1;
      const n = guestRequests;
      await new Promise((r) => setTimeout(r, 5));
      return new Response(JSON.stringify({ token: `tok-${n}`, user_id: `guest_${n}` }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }
    return new Response("{}", { status: 404 });
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
});

describe("guestSession", () => {
  test("concurrent calls share one request", async () => {
    const [a, b] = await Promise.all([guestSession(), guestSession()]);
    expect(guestRequests).toBe(1);
    expect(a.token).toBe("tok-1");
    expect(b.token).toBe("tok-1");
    expect(stored.get("pylon:test:token")).toBe("tok-1");
  });

  test("a later call after the first settles makes a new request", async () => {
    await guestSession();
    await guestSession();
    expect(guestRequests).toBe(2);
  });
});

describe("account changes", () => {
  const calls: { url: string; method?: string; body?: unknown }[] = [];
  const answer = (status: number, body: unknown) => {
    calls.length = 0;
    globalThis.fetch = (async (url: string, init?: RequestInit) => {
      calls.push({
        url: String(url),
        method: init?.method,
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      return new Response(JSON.stringify(body), { status });
    }) as typeof fetch;
  };

  test("the error of an email change names the proof the account needs", async () => {
    answer(401, { error: { code: "PROOF_REQUIRED", message: "Prove it.", method: "totp" } });
    const err = await requestEmailChange("new@example.com").catch((e) => e);
    expect(err).toBeInstanceOf(AuthError);
    expect([err.code, err.method]).toEqual(["PROOF_REQUIRED", "totp"]);

    answer(200, { sent: true });
    await requestEmailChange("new@example.com", { code: "123456" });
    expect(calls[0]?.body).toEqual({ newEmail: "new@example.com", code: "123456" });
  });

  test("TOTP enrollment sends the proof", async () => {
    answer(200, { secret: "s", url: "otpauth://x", issuer: "i", account: "a" });
    await enrollTotp({ currentPassword: "pw" });
    expect(calls[0]).toMatchObject({
      url: "http://test.invalid/api/auth/totp/enroll",
      body: { currentPassword: "pw" },
    });
  });

  test("a finished email change stores the new session", async () => {
    stored.set("pylon:test:token", "old");
    answer(200, { changed: true, email: "new@example.com", token: "new", user_id: "u1" });
    await confirmEmailChange("link-token");
    expect(stored.get("pylon:test:token")).toBe("new");
  });

  test("an account id is escaped in the path", async () => {
    answer(200, { unlinked: true });
    await unlinkAccount("a/b");
    expect(calls[0]).toMatchObject({
      url: "http://test.invalid/api/auth/accounts/a%2Fb",
      method: "DELETE",
    });
  });
});
