// Connects the sync engine to the React Native app lifecycle.
//
// iOS suspends a backgrounded app within seconds and its socket closes;
// Android can kill the socket too. The engine closes its connection when
// the app goes to the background (after it sends queued writes), and
// pulls and connects again at once when the app comes back. When NetInfo
// reports the network back, the engine reconnects without waiting out
// its backoff.

import NetInfo from "@react-native-community/netinfo";
import { AppState } from "react-native";

export interface LifecycleEngine {
  enterBackground(): Promise<void>;
  enterForeground(): Promise<void>;
  networkBecameAvailable(): void;
}

/** Start following the app lifecycle. Returns a function that stops. */
export function followAppLifecycle(engine: LifecycleEngine): () => void {
  const appState = AppState.addEventListener("change", (state) => {
    // "inactive" (iOS app switcher, incoming call) is not a background.
    if (state === "background") void engine.enterBackground();
    else if (state === "active") void engine.enterForeground();
  });
  // `null` until the first report, which only gives the current state.
  let connected: boolean | null = null;
  const unsubscribeNetwork = NetInfo.addEventListener((state) => {
    const now = state.isConnected === true;
    if (connected === false && now) engine.networkBecameAvailable();
    connected = now;
  });
  // A listener gets changes only. An app launched in the background (a
  // background task, a silent push), or one that went there during
  // startup, is already there.
  if (AppState.currentState === "background") void engine.enterBackground();
  return () => {
    appState.remove();
    unsubscribeNetwork();
  };
}
