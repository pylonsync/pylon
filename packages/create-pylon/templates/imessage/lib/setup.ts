// Shapes the Setup page reads, and the checks it shows. No Pylon imports, so
// a test runs them without a server.

export interface SetupStatus {
  transport: "sendblue" | "relay" | null;
  dryRun: boolean;
  checklist: { key: string; label: string; ok: boolean; hint: string }[];
  provider: { configured: boolean; provider: string | null };
  ownerConfigured: boolean;
  appUrlSet: boolean;
  devMode: boolean;
  baseUrl: string;
  webhookUrl: string;
  relayUrl: string;
}

export interface TransportStateView {
  name: string;
  lastInboundAt: string | null;
  lastOutboundAt: string | null;
  lastError: string | null;
  lastErrorAt: string | null;
  relayLastSeenAt: string | null;
  relayVersion: string | null;
  relayHost: string | null;
}

export interface SettingsView {
  ownerName: string;
  timezone: string;
  unknownSenderPolicy: "ignore" | "reply_once";
  unknownSenderReply: string;
  rateLimitPerHour: number;
  paused: boolean;
}

/**
 * The fields of `next` that differ from `initial`, the values the form opened
 * with. A save sends only these, so it cannot undo a change made elsewhere
 * (another tab pausing the assistant) while the form was open.
 */
export function changedSettings(initial: SettingsView, next: SettingsView): Partial<SettingsView> {
  const patch: Partial<SettingsView> = {};
  for (const key of Object.keys(next) as (keyof SettingsView)[]) {
    if (next[key] !== initial[key]) (patch as Record<string, unknown>)[key] = next[key];
  }
  return patch;
}

/** The range for "Replies per contact per hour". */
export const MIN_RATE_LIMIT = 1;
export const MAX_RATE_LIMIT = 500;

/**
 * Read the typed hourly limit. Only digits are accepted, so "1,5", "1.5" or
 * "1e2" is null, not a different number. Null also for a value out of range.
 */
export function parseRateLimit(input: string): number | null {
  const text = input.trim();
  if (!/^\d{1,4}$/.test(text)) return null;
  const value = Number(text);
  return value >= MIN_RATE_LIMIT && value <= MAX_RATE_LIMIT ? value : null;
}

/** A relay that synced in the last 30 seconds is online. */
export function relayOnline(lastSeen: string | null, now = Date.now()): boolean {
  return lastSeen !== null && now - new Date(lastSeen).getTime() < 30_000;
}

/** Setup problems that stop the assistant from answering, for the nav badge. */
export function setupIssueCount(s: SetupStatus | null): number {
  if (!s) return 0;
  let n = 0;
  if (!s.transport) n += 1;
  n += s.checklist.filter((c) => !c.ok).length;
  if (!s.provider.configured) n += 1;
  if (!s.ownerConfigured) n += 1;
  return n;
}

/** The timezones the settings offer. A saved zone that is not here is added at the top. */
export const TIMEZONES = [
  "America/New_York",
  "America/Chicago",
  "America/Denver",
  "America/Phoenix",
  "America/Los_Angeles",
  "America/Anchorage",
  "Pacific/Honolulu",
  "Europe/London",
  "Europe/Berlin",
  "Asia/Tokyo",
  "Australia/Sydney",
  "UTC",
];
