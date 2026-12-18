// Multi-tab broker unit tests. These exercise election + promotion
// across multiple in-process MultiTabBroker instances sharing a real
// BroadcastChannel (Bun provides one in its test runtime). No SyncEngine
// here — the engine-level integration is covered by separate scenario
// tests that pair this broker with a TestServer.

import { afterEach, describe, expect, test } from "bun:test";

import { MultiTabBroker } from "./multi-tab";

const channel = (suffix: string) => `pylon-test:${suffix}:${Math.random()}`;

interface Tab {
  broker: MultiTabBroker;
  events: { type: string; data: unknown }[];
}

function makeTab(channelName: string): Promise<Tab> {
  return new Promise((resolve) => {
    const events: Tab["events"][number][] = [];
    const broker = new MultiTabBroker();
    let promoted = false;
    let demoted = false;
    broker.start(channelName, {
      onPromote: () => {
        events.push({ type: "promote", data: broker.self.tabId });
        promoted = true;
      },
      onDemote: () => {
        events.push({ type: "demote", data: broker.self.tabId });
        demoted = true;
      },
      onAppMessage: (payload, from) => {
        events.push({ type: "app", data: { payload, from } });
      },
      onLeave: (tabId) => {
        events.push({ type: "leave", data: tabId });
      },
    });
    // Give the election a beat to settle.
    setTimeout(() => resolve({ broker, events }), 350);
    // Silence unused-var lint.
    void promoted;
    void demoted;
  });
}

describe("MultiTabBroker", () => {
  const tabs: Tab[] = [];
  afterEach(() => {
    for (const t of tabs) t.broker.stop();
    tabs.length = 0;
  });

  test("a single tab promotes itself", async () => {
    const ch = channel("single");
    const a = await makeTab(ch);
    tabs.push(a);
    expect(a.broker.isLeader()).toBe(true);
    expect(a.events.some((e) => e.type === "promote")).toBe(true);
  });

  test("two tabs converge on one leader (earlier startTime wins)", async () => {
    const ch = channel("two-tabs");
    const a = await makeTab(ch);
    tabs.push(a);
    // Wait a beat so b's startTime is strictly greater.
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeTab(ch);
    tabs.push(b);

    // Give the second tab a moment to see the first's hello/here.
    await new Promise((r) => setTimeout(r, 200));

    expect(a.broker.isLeader()).toBe(true);
    expect(b.broker.isLeader()).toBe(false);
  });

  test("leader broadcasts reach the other tab as app events", async () => {
    const ch = channel("broadcast");
    const a = await makeTab(ch);
    tabs.push(a);
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeTab(ch);
    tabs.push(b);
    await new Promise((r) => setTimeout(r, 100));

    a.broker.broadcastApp({ type: "applied", n: 1 });
    a.broker.broadcastApp({ type: "applied", n: 2 });

    await new Promise((r) => setTimeout(r, 80));

    const appEvents = b.events.filter((e) => e.type === "app");
    expect(appEvents.length).toBe(2);
    expect((appEvents[0].data as { payload: { n: number } }).payload.n).toBe(1);
    expect((appEvents[1].data as { payload: { n: number } }).payload.n).toBe(2);
  });

  test("a tab does not receive its own broadcasts", async () => {
    const ch = channel("no-echo");
    const a = await makeTab(ch);
    tabs.push(a);
    a.events.length = 0;

    a.broker.broadcastApp({ type: "applied", n: 1 });
    await new Promise((r) => setTimeout(r, 50));

    const appEvents = a.events.filter((e) => e.type === "app");
    expect(appEvents.length).toBe(0);
  });

  test("here.leaderTabId is rejected when sender isn't the computed winner", async () => {
    // A tab with a (legitimately) larger startTime broadcasts `here`
    // claiming itself as leader. A late joiner with a smaller-start
    // peer in its roster must NOT honor the bogus claim.
    const ch = channel("here-validation");
    const a = await makeTab(ch);
    tabs.push(a);
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeTab(ch);
    tabs.push(b);
    await new Promise((r) => setTimeout(r, 200));

    // A is the legitimate leader (earlier startTime). Have B forge
    // a `here` claiming itself as leader. The internal channel send
    // is private; we reach into the broker.
    const bInternal = b.broker as unknown as {
      send(msg: unknown): void;
      self: { tabId: string; startTime: number };
    };
    bInternal.send({
      type: "here",
      tab: bInternal.self,
      leaderTabId: bInternal.self.tabId,
      roster: [bInternal.self],
    });

    await new Promise((r) => setTimeout(r, 80));

    // A remains leader because its lead validation rejects B's claim
    // (B is not the smallest startTime in A's roster).
    expect(a.broker.isLeader()).toBe(true);
  });

  test("a follower's bye fires onLeave on every other tab", async () => {
    // Regression for codex round-6 P2: when a follower closes, the
    // leader (and any other tab) needs to know which tabId left so it
    // can scrub forwarded-sub state for that peer. Pre-fix the broker
    // dropped the bye-sender from its roster silently and the engine
    // kept fanning WS traffic at a dead tab forever.
    const ch = channel("bye-fires-onleave");
    const a = await makeTab(ch);
    tabs.push(a);
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeTab(ch);
    tabs.push(b);
    await new Promise((r) => setTimeout(r, 200));

    const bId = b.broker.self.tabId;

    // b stops gracefully — broadcasts `bye`.
    b.broker.stop();
    // Remove b from tabs so afterEach doesn't double-stop it.
    tabs.splice(tabs.indexOf(b), 1);
    await new Promise((r) => setTimeout(r, 80));

    const leaveEvents = a.events.filter((e) => e.type === "leave");
    expect(leaveEvents.length).toBe(1);
    expect(leaveEvents[0].data).toBe(bId);
  });

  test("when the leader stops, a follower is promoted", async () => {
    const ch = channel("promote-on-stop");
    const a = await makeTab(ch);
    tabs.push(a);
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeTab(ch);
    tabs.push(b);

    await new Promise((r) => setTimeout(r, 200));
    expect(a.broker.isLeader()).toBe(true);
    expect(b.broker.isLeader()).toBe(false);

    // Leader exits. The `bye` message lets the follower re-elect
    // without waiting for the heartbeat-timeout.
    a.broker.stop();

    // Re-election needs an election-settle window after the `bye`.
    await new Promise((r) => setTimeout(r, 400));

    expect(b.broker.isLeader()).toBe(true);
    expect(
      b.events.filter((e) => e.type === "promote").length,
    ).toBeGreaterThanOrEqual(1);
  });

  test("a visible tab wins leadership over an older background tab", async () => {
    const ch = channel("visible-beats-hidden");
    let aHidden = false;
    const makeControlled = (isHidden: () => boolean): Promise<Tab> =>
      new Promise((resolve) => {
        const events: Tab["events"][number][] = [];
        const broker = new MultiTabBroker({ isHidden });
        broker.start(ch, {
          onPromote: () => events.push({ type: "promote", data: broker.self.tabId }),
          onDemote: () => events.push({ type: "demote", data: broker.self.tabId }),
          onAppMessage: (payload, from) => events.push({ type: "app", data: { payload, from } }),
          onLeave: (tabId) => events.push({ type: "leave", data: tabId }),
        });
        setTimeout(() => resolve({ broker, events }), 350);
      });

    const a = await makeControlled(() => aHidden);
    tabs.push(a);
    expect(a.broker.isLeader()).toBe(true);

    // Tab A goes into the background, then Tab B opens in the foreground.
    aHidden = true;
    await new Promise((r) => setTimeout(r, 20));
    const b = await makeControlled(() => false);
    tabs.push(b);
    await new Promise((r) => setTimeout(r, 350));

    expect(b.broker.isLeader()).toBe(true);
    expect(a.broker.isLeader()).toBe(false);
    expect(a.events.some((e) => e.type === "demote")).toBe(true);

    // Even if Tab A's throttled heartbeat fires later while still hidden,
    // visible Tab B keeps leadership.
    const aInternal = a.broker as unknown as {
      send(msg: unknown): void;
      self: { tabId: string; startTime: number };
    };
    aInternal.send({
      type: "lead",
      tab: { ...aInternal.self, hidden: true },
    });
    await new Promise((r) => setTimeout(r, 350));
    expect(b.broker.isLeader()).toBe(true);
    expect(a.broker.isLeader()).toBe(false);
  });
});
