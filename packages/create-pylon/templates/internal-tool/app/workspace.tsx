"use client";

import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { callFn, db, getSync, useRouter } from "@pylonsync/react";
import { useAuth } from "@pylonsync/client";
import { Inbox } from "lucide-react";
import { AppShell } from "@/components/app-shell";
import { CommandPalette } from "@/components/command-palette";
import { LoadingScreen } from "@/components/loading-screen";
import { TeamGate } from "@/components/team-gate";
import { BRAND } from "@/lib/brand";
import type { SearchItem } from "@/lib/search";
import { withRequestParam, type ActivityRow, type RequestRow } from "@/lib/requests";
import { ROLES, isRole, type Role } from "@/lib/team";
import { useTheme } from "@/lib/theme";

interface MemberRow {
  id: string;
  email: string;
  userId?: string | null;
  role: string;
  invitedBy?: string | null;
  invitedAt?: string | null;
  joinedAt?: string | null;
}
interface UserRow {
  id: string;
  email: string;
  displayName?: string | null;
  emailVerified?: string | null;
}
interface SettingsRow {
  id: string;
  workspaceName: string;
}

/** A person on the team: their Member row with the name from their account. */
export interface Teammate {
  /** The Member row id. */
  id: string;
  userId: string;
  email: string;
  name: string;
  role: Role;
  joinedAt: string | null;
  /**
   * True when the account has a verified email. Only such an account can be
   * an admin (functions/setRole.ts). A demo teammate has none. Null while
   * the account's User row is not in the replica yet.
   */
  verified: boolean | null;
}

/** An invite that nobody has used yet: a Member row with no account. */
export interface OpenInvite {
  /** The Member row id. */
  id: string;
  email: string;
  invitedByName: string | null;
  invitedAt: string | null;
}

export interface WorkspaceData {
  me: { userId: string; name: string; email: string; role: Role };
  isAdmin: boolean;
  workspaceName: string;
  team: Teammate[];
  invites: OpenInvite[];
  requests: RequestRow[];
  activities: ActivityRow[];
  /**
   * The number beside each nav link, keyed by href. Page headers read the same
   * map, so the sidebar and the page cannot disagree.
   */
  navCounts: Record<string, number>;
  loading: boolean;
}

/**
 * The synced entities the policies show to team members only (app.ts).
 * Invite does not sync, and only an admin can read it.
 */
const TEAM_ENTITIES = ["User", "Member", "Settings", "Request", "Activity"] as const;

/**
 * How long the workspace waits for the reconcile and for the replica to hold
 * the team's rows, both together.
 */
const TEAM_LOAD_TIMEOUT_MS = 15_000;

interface Replica {
  reconcileAndWait(entities: string[]): Promise<boolean>;
  store: { list(entity: string): Array<Record<string, unknown>> };
}

/**
 * The localStorage key that marks the account's team load as complete. The
 * replica is stored across page loads, so the mark is too. With no mark (a
 * load that failed or timed out, or one from before the mark existed), the
 * next load reconciles again, also when the replica holds the account's
 * Member row: the other entities can still be missing.
 */
const teamLoadedKey = (userId: string) => `__APP_NAME_KEBAB__:team-loaded:${userId}`;

function teamLoaded(userId: string): boolean {
  try {
    return window.localStorage.getItem(teamLoadedKey(userId)) === "1";
  } catch {
    return false;
  }
}

function setTeamLoaded(userId: string, loaded: boolean): void {
  try {
    if (loaded) window.localStorage.setItem(teamLoadedKey(userId), "1");
    else window.localStorage.removeItem(teamLoadedKey(userId));
  } catch {
    // Storage blocked: the next load reconciles again.
  }
}

/**
 * Make the replica hold the team's rows before the workspace shows.
 *
 * The first sync can run before `joinTeam` put the account on the team, when
 * the policies showed it none of the team's rows, and a later pull sends only
 * rows that change after it. So after a join, when the replica does not hold
 * this account's Member row, or when no earlier load completed, reconcile
 * the team's entities and wait until every fetch succeeded and its rows are
 * in this tab's replica.
 */
async function loadTeamRows(replica: Replica, userId: string, joined: boolean): Promise<void> {
  const linked = () => replica.store.list("Member").some((m) => m.userId === userId);
  if (!joined && linked() && teamLoaded(userId)) return;
  setTeamLoaded(userId, false);
  const deadline = Date.now() + TEAM_LOAD_TIMEOUT_MS;
  // The reconcile can wait for queued writes, slow fetches and retries, so
  // the deadline covers it too.
  const reconcile: { loaded: boolean | null; error: unknown } = { loaded: null, error: null };
  replica.reconcileAndWait([...TEAM_ENTITIES]).then(
    (loaded) => {
      reconcile.loaded = loaded;
    },
    (error: unknown) => {
      reconcile.error = error ?? new Error("The team data did not load.");
    },
  );
  for (;;) {
    if (reconcile.error) throw reconcile.error;
    if (reconcile.loaded === false) throw new Error("The team data did not load.");
    if (reconcile.loaded && linked()) break;
    if (Date.now() >= deadline) throw new Error("The team data did not load.");
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  setTeamLoaded(userId, true);
}

type Access =
  | { state: "checking" }
  | { state: "member"; role: Role }
  | { state: "outside"; email: string }
  | { state: "failed"; message: string };

/**
 * The app shell, and the ONLY place that touches `db`.
 *
 * Every screen below receives plain data through the render prop and reports
 * changes through callbacks, so the components in `components/` render from
 * fixtures in a test with nothing mocked.
 *
 * First it calls `joinTeam`, which puts an invited or listed account on the
 * team. An account that is not on the team sees the "not on this team"
 * screen. The policies show it no rows in any case.
 *
 * Then the replica loads the team's rows (see `loadTeamRows`).
 */
export function Workspace({
  pathname,
  children,
}: {
  pathname: string;
  children: (data: WorkspaceData) => React.ReactNode;
}) {
  const { signOut, userId } = useAuth();
  const [access, setAccess] = useState<Access>({ state: "checking" });
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!userId) return;
    let live = true;
    setAccess({ state: "checking" });
    callFn<{ member: boolean; role: string | null; email: string; joined: boolean }>("joinTeam", {})
      .then(async (result) => {
        if (result.member) await loadTeamRows(getSync(), userId, result.joined);
        if (!live) return;
        setAccess(
          result.member && isRole(result.role)
            ? { state: "member", role: result.role }
            : { state: "outside", email: result.email },
        );
      })
      .catch((err) => {
        if (!live) return;
        setAccess({
          state: "failed",
          message: err instanceof Error ? err.message : "The server did not answer.",
        });
      });
    return () => {
      live = false;
    };
  }, [userId, attempt]);

  if (!userId || access.state === "checking") return <LoadingScreen />;
  if (access.state !== "member") {
    return (
      <TeamGate
        email={access.state === "outside" ? access.email : null}
        error={access.state === "failed" ? access.message : null}
        onRetry={() => setAttempt((n) => n + 1)}
        onSignOut={() => void signOut()}
      />
    );
  }
  return (
    <TeamWorkspace
      pathname={pathname}
      userId={userId}
      joinedRole={access.role}
      onSignOut={() => void signOut()}
    >
      {children}
    </TeamWorkspace>
  );
}

function TeamWorkspace({
  pathname,
  userId,
  joinedRole,
  onSignOut,
  children,
}: {
  pathname: string;
  userId: string;
  joinedRole: Role;
  onSignOut: () => void;
  children: (data: WorkspaceData) => React.ReactNode;
}) {
  const router = useRouter();
  const [theme, setTheme] = useTheme();
  const { data: memberRows } = db.useQuery<MemberRow>("Member");
  const { data: users } = db.useQuery<UserRow>("User");
  const { data: settingsRows } = db.useQuery<SettingsRow>("Settings");
  const { data: requestRows, loading: loadingRequests } = db.useQuery<RequestRow>("Request");
  const { data: activityRows } = db.useQuery<ActivityRow>("Activity");

  const [paletteOpen, setPaletteOpen] = useState(false);
  const seeded = useRef(false);

  const requests = useMemo(() => requestRows ?? [], [requestRows]);
  const members = memberRows ?? [];
  const userById = useMemo(() => new Map((users ?? []).map((u) => [u.id, u] as const)), [users]);
  const nameOf = useCallback(
    (id: string | null | undefined) => {
      const user = userById.get(id ?? "");
      return user ? user.displayName || user.email : null;
    },
    [userById],
  );

  // The synced Member row holds the live role, so a role change shows at once.
  const mine = members.find((m) => m.userId === userId);
  const role: Role = mine && isRole(mine.role) ? mine.role : joinedRole;
  const meUser = userById.get(userId);
  const me = {
    userId,
    name: meUser?.displayName || meUser?.email || "",
    email: meUser?.email ?? mine?.email ?? "",
    role,
  };
  const isAdmin = role === "admin";

  // A brand-new workspace gets a demo queue once, when an admin first signs
  // in. `seedWorkspace` does nothing when any request exists, and the ref
  // stops a re-render from sending a second call.
  useEffect(() => {
    if (!isAdmin || loadingRequests || seeded.current) return;
    seeded.current = true;
    if (requests.length > 0) return;
    callFn("seedWorkspace", {}).catch(() => {
      // A failed seed leaves an empty queue, which works: the list has an
      // empty state with the "New request" button.
      seeded.current = false;
    });
  }, [isAdmin, loadingRequests, requests.length]);

  // ⌘K / Ctrl+K anywhere, and "/" when the focus is not in a text field.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const target = event.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
      } else if (event.key === "/" && !typing) {
        event.preventDefault();
        setPaletteOpen(true);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const team: Teammate[] = members
    .filter((m): m is MemberRow & { userId: string } => !!m.userId)
    .map((m) => {
      const account = userById.get(m.userId);
      return {
        id: m.id,
        userId: m.userId,
        email: m.email,
        name: nameOf(m.userId) || m.email,
        role: isRole(m.role) ? m.role : "member",
        joinedAt: m.joinedAt ?? m.invitedAt ?? null,
        verified: account ? !!account.emailVerified : null,
      };
    })
    .sort((a, b) => a.name.localeCompare(b.name));

  // A teammate's User row can arrive before `joinTeam` links it to the
  // Member row, while the read policy still hides it, so the replica never
  // gets it. Fetch the accounts again when a linked member has none.
  const missingAccounts = team
    .filter((m) => m.verified === null)
    .map((m) => m.userId)
    .sort()
    .join(",");
  const fetchedFor = useRef("");
  useEffect(() => {
    if (!missingAccounts || fetchedFor.current === missingAccounts) return;
    fetchedFor.current = missingAccounts;
    void getSync().reconcile(["User"]);
  }, [missingAccounts]);
  const invites: OpenInvite[] = members
    .filter((m) => !m.userId)
    .map((m) => ({
      id: m.id,
      email: m.email,
      invitedByName: nameOf(m.invitedBy),
      invitedAt: m.invitedAt ?? null,
    }))
    .sort((a, b) => (b.invitedAt ?? "").localeCompare(a.invitedAt ?? ""));

  const searchIndex = useMemo<SearchItem[]>(
    () =>
      requests.map((request) => ({
        id: request.id,
        type: "request",
        title: request.title,
        subtitle: request.requesterName,
        href: withRequestParam("/", "", request.id),
        keywords: request.details ?? undefined,
      })),
    [requests],
  );

  const navCounts = {
    "/": requests.filter((r) => r.status === "pending").length,
    "/team": team.length,
  };

  const data: WorkspaceData = {
    me,
    isAdmin,
    workspaceName: settingsRows?.[0]?.workspaceName || BRAND.name,
    team,
    invites,
    requests,
    activities: activityRows ?? [],
    navCounts,
    loading: loadingRequests,
  };

  return (
    <AppShell
      sidebar={{
        workspaceName: data.workspaceName,
        user: { name: me.name, email: me.email, role: ROLES.find((r) => r.id === role)?.label ?? role },
        pathname,
        counts: navCounts,
        onOpenCommand: () => setPaletteOpen(true),
        onSignOut,
        theme,
        onThemeChange: setTheme,
      }}
    >
      {children(data)}

      <CommandPalette
        open={paletteOpen}
        items={searchIndex}
        actions={[
          { id: "new-request", label: "New request", run: () => router.push("/?new=request") },
          { id: "go-team", label: "Go to Team", run: () => router.push("/team") },
          { id: "go-settings", label: "Go to Settings", run: () => router.push("/settings") },
        ]}
        placeholder="Search requests…"
        icons={{ request: <Inbox /> }}
        onClose={() => setPaletteOpen(false)}
        onSelect={(item) => router.push(item.href)}
      />
    </AppShell>
  );
}
