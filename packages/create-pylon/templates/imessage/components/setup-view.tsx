"use client";

import { useState } from "react";
import { Pencil, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { ConnectGuides } from "@/components/connect-guides";
import { PageHeader } from "@/components/page-header";
import { SettingsSheet } from "@/components/settings-sheet";
import { SetupStatusGrid } from "@/components/setup-status";
import type { SettingsView, SetupStatus, TransportStateView } from "@/lib/setup";

/**
 * What the server is configured with and whether each part works, the
 * assistant settings, and how to connect a transport. The server environment
 * holds the secrets; this page shows only whether each one is set.
 */
export function SetupView({
  status,
  transport,
  settings,
  settingsLoaded,
  hasDemo,
  onSaveSettings,
  onClearDemo,
}: {
  status: SetupStatus | null;
  transport: TransportStateView | null;
  settings: SettingsView;
  /** False until the Settings row has synced. Until then `settings` holds defaults. */
  settingsLoaded: boolean;
  hasDemo: boolean;
  onSaveSettings: (patch: Partial<SettingsView>) => Promise<void>;
  onClearDemo: () => Promise<void>;
}) {
  const [editing, setEditing] = useState(false);
  const [clearing, setClearing] = useState(false);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <PageHeader title="Setup" description="The server settings, and whether each part works." />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-[860px] flex-col gap-8 px-3 py-6 md:px-6 md:py-8">
          {status ? (
            <SetupStatusGrid status={status} transport={transport} />
          ) : (
            <div className="grid gap-3 sm:grid-cols-2" aria-busy="true">
              {[0, 1, 2, 3].map((i) => (
                <Skeleton key={i} className="h-28 rounded-xl" />
              ))}
            </div>
          )}

          <Card>
            <CardHeader>
              <CardTitle>Assistant settings</CardTitle>
              <CardDescription>How the assistant answers, and when it stays quiet.</CardDescription>
              <CardAction>
                <Button variant="outline" disabled={!settingsLoaded} onClick={() => setEditing(true)}>
                  <Pencil />
                  Edit
                </Button>
              </CardAction>
            </CardHeader>
            <CardContent>
              {settingsLoaded ? (
                <SettingsSummary settings={settings} />
              ) : (
                <Skeleton className="h-36 rounded-lg" aria-busy="true" />
              )}
            </CardContent>
          </Card>

          <ConnectGuides status={status} />

          {hasDemo ? (
            <Card>
              <CardHeader>
                <CardTitle>Sample data</CardTitle>
                <CardDescription>
                  The sample conversations show the layout. Remove them when real texts arrive.
                </CardDescription>
                <CardAction>
                  <Button variant="outline" onClick={() => setClearing(true)}>
                    <Trash2 />
                    Remove
                  </Button>
                </CardAction>
              </CardHeader>
            </Card>
          ) : null}
        </div>
      </div>

      {/* Edit is disabled until the first sync, so the form starts from the
          stored values. A later resync does not close it: the form keeps
          its draft. */}
      <SettingsSheet open={editing} onOpenChange={setEditing} settings={settings} onSave={onSaveSettings} />
      <ConfirmDialog
        open={clearing}
        onOpenChange={setClearing}
        title="Remove the sample data?"
        description="This deletes the sample contacts and everything in their threads: messages, notes, and reminders, including ones added after setup. Other contacts stay. You cannot undo this."
        confirmLabel="Remove"
        pendingLabel="Removing…"
        onConfirm={onClearDemo}
      />
    </div>
  );
}

function SettingsSummary({ settings }: { settings: SettingsView }) {
  const rows: { label: string; value: string }[] = [
    { label: "Your name", value: settings.ownerName || "Not set" },
    { label: "Timezone", value: settings.timezone },
    { label: "Replies per contact per hour", value: String(settings.rateLimitPerHour) },
    {
      label: "Numbers not on the allowlist",
      value: settings.unknownSenderPolicy === "reply_once" ? "Get one fixed reply" : "Get no reply",
    },
    { label: "Assistant", value: settings.paused ? "Paused" : "On" },
  ];
  return (
    <dl className="grid gap-x-6 gap-y-3 text-[13px] sm:grid-cols-2">
      {rows.map((row) => (
        <div key={row.label} className="flex flex-col gap-0.5">
          <dt className="text-muted-foreground">{row.label}</dt>
          <dd className="font-medium">{row.value}</dd>
        </div>
      ))}
    </dl>
  );
}
