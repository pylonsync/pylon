// The engine closes its connection when the app goes to the background,
// and reconnects at once when it comes back or the network returns.

import { expect, mock, test } from "bun:test";

let appStateListener: ((state: string) => void) | null = null;
let netListener: ((state: { isConnected: boolean | null }) => void) | null = null;
let removed = 0;

let currentState = "active";
mock.module("react-native", () => ({
  AppState: {
    get currentState() {
      return currentState;
    },
    addEventListener: (_: string, fn: (state: string) => void) => {
      appStateListener = fn;
      return { remove: () => void (removed += 1) };
    },
  },
}));
mock.module("@react-native-community/netinfo", () => ({
  default: {
    addEventListener: (fn: (state: { isConnected: boolean | null }) => void) => {
      netListener = fn;
      return () => void (removed += 1);
    },
  },
}));

const { followAppLifecycle } = await import("./lifecycle");

test("app state and network changes drive the engine", () => {
  const calls: string[] = [];
  const stop = followAppLifecycle({
    enterBackground: async () => void calls.push("background"),
    enterForeground: async () => void calls.push("foreground"),
    networkBecameAvailable: () => void calls.push("network"),
  });

  appStateListener!("inactive");
  appStateListener!("background");
  appStateListener!("active");
  expect(calls).toEqual(["background", "foreground"]);

  // The first report gives the current state only.
  netListener!({ isConnected: true });
  netListener!({ isConnected: false });
  netListener!({ isConnected: true });
  netListener!({ isConnected: true });
  expect(calls).toEqual(["background", "foreground", "network"]);

  stop();
  expect(removed).toBe(2);
});

test("an app that starts in the background puts the engine there", () => {
  currentState = "background";
  const calls: string[] = [];
  const stop = followAppLifecycle({
    enterBackground: async () => void calls.push("background"),
    enterForeground: async () => void calls.push("foreground"),
    networkBecameAvailable: () => void calls.push("network"),
  });
  expect(calls).toEqual(["background"]);
  appStateListener!("active");
  expect(calls).toEqual(["background", "foreground"]);
  stop();
  currentState = "active";
});
