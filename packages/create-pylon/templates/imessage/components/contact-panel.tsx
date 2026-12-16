"use client";

import { useState, type ReactNode } from "react";
import { Bell, NotebookPen, Pencil, Sparkles } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { NoteList, type PanelNote } from "@/components/contact-notes";
import { ReminderList, type PanelReminder } from "@/components/contact-reminders";
import { PersonAvatar } from "@/components/person-avatar";
import { RenameContactDialog } from "@/components/rename-contact-dialog";
import { ago } from "@/lib/format";
import { formatHandle } from "@/lib/handles";

export type { PanelNote, PanelReminder };

export interface PanelActivity {
  id: string;
  label: string;
  at: string;
}
export interface PanelRun {
  status: string;
  steps: number;
  updatedAt: string;
  error: string | null;
}

export type ContactStatus = "allowed" | "unknown" | "blocked";

const STATUS_OPTIONS: { value: ContactStatus; label: string }[] = [
  { value: "allowed", label: "Allowed" },
  { value: "unknown", label: "Not listed" },
  { value: "blocked", label: "Blocked" },
];

function statusHelp(status: ContactStatus, optedOut: boolean): string {
  if (optedOut) return "This person texted STOP. Nothing goes to them until they text START.";
  if (status === "allowed") return "The assistant answers texts from this number.";
  if (status === "blocked") return "Texts are stored and never answered.";
  return "Texts are stored for you to review. The assistant does not answer.";
}

/**
 * Everything about one contact: the name, whether the assistant answers
 * them, what the assistant did, and the notes and reminders it keeps.
 */
export function ContactPanel({
  name,
  handle,
  status,
  optedOut,
  unanswered,
  notes,
  reminders,
  run,
  activity,
  onStatus,
  onRename,
  onAnswerNow,
  onDeleteNote,
  onCancelReminder,
}: {
  name: string | null;
  handle: string;
  status: ContactStatus;
  optedOut: boolean;
  unanswered: number;
  notes: PanelNote[];
  reminders: PanelReminder[];
  run: PanelRun | null;
  activity: PanelActivity[];
  onStatus: (status: ContactStatus) => void;
  onRename: (name: string) => Promise<void>;
  onAnswerNow: () => void;
  onDeleteNote: (id: string) => Promise<void>;
  onCancelReminder: (id: string) => Promise<void>;
}) {
  const [renaming, setRenaming] = useState(false);

  return (
    <div className="flex flex-col gap-6 px-4 pt-4 pb-6">
      <div className="flex flex-col items-center pt-2 text-center">
        <PersonAvatar name={name} handle={handle} size="lg" />
        <div className="mt-3 flex items-center gap-1">
          <p className="text-[17px] font-semibold tracking-[-0.015em]">{name ?? "No name"}</p>
          <Button
            variant="ghost"
            size="icon-xs"
            onClick={() => setRenaming(true)}
            aria-label={name ? "Change name" : "Add a name"}
            className="text-muted-foreground"
          >
            <Pencil />
          </Button>
        </div>
        <p className="mt-0.5 font-mono text-[12px] text-muted-foreground">{formatHandle(handle)}</p>
      </div>

      <Card size="sm">
        <CardHeader>
          <CardTitle className="text-[13px]">Assistant replies to this person</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-2.5">
          <ToggleGroup
            variant="outline"
            spacing={0}
            value={[status]}
            onValueChange={(next: string[]) => {
              const picked = next[0] as ContactStatus | undefined;
              if (picked && picked !== status) onStatus(picked);
            }}
            aria-label="Allowlist status"
            className="w-full"
          >
            {STATUS_OPTIONS.map((o) => (
              <ToggleGroupItem key={o.value} value={o.value} className="flex-1 text-[12px]">
                {o.label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          <CardDescription className="text-[12px] leading-snug">{statusHelp(status, optedOut)}</CardDescription>
          {unanswered > 0 && status === "allowed" && !optedOut ? (
            <Button onClick={onAnswerNow} className="w-full rounded-full bg-bubble-out text-bubble-out-text hover:bg-bubble-out/90">
              Answer {unanswered} unanswered text{unanswered === 1 ? "" : "s"}
            </Button>
          ) : null}
        </CardContent>
      </Card>

      <PanelSection icon={<Sparkles />} title="Assistant activity">
        {run ? (
          <p className="mb-2 text-[12px] text-muted-foreground">
            Last run {run.status === "running" ? "is writing now" : run.status} · {run.steps} step
            {run.steps === 1 ? "" : "s"} · {ago(run.updatedAt)}
            {run.error ? <span className="mt-1 block text-destructive">{run.error}</span> : null}
          </p>
        ) : null}
        {activity.length === 0 ? (
          <PanelEmpty>No tool use yet.</PanelEmpty>
        ) : (
          <ul className="flex flex-col gap-1.5">
            {activity.map((a) => (
              <li key={a.id} className="text-[13px] leading-snug">
                {a.label}
                <span className="ml-1.5 text-[11px] text-muted-foreground">{ago(a.at)}</span>
              </li>
            ))}
          </ul>
        )}
      </PanelSection>

      <PanelSection icon={<NotebookPen />} title={`Notes${notes.length ? ` (${notes.length})` : ""}`}>
        {notes.length === 0 ? (
          <PanelEmpty>The assistant saves facts here when this person tells it something.</PanelEmpty>
        ) : (
          <NoteList notes={notes} onDelete={onDeleteNote} />
        )}
      </PanelSection>

      <PanelSection icon={<Bell />} title="Reminders">
        {reminders.length === 0 ? (
          <PanelEmpty>No reminders.</PanelEmpty>
        ) : (
          <ReminderList reminders={reminders} onCancel={onCancelReminder} />
        )}
      </PanelSection>

      <RenameContactDialog
        open={renaming}
        onOpenChange={setRenaming}
        currentName={name ?? ""}
        handle={handle}
        onSave={onRename}
      />
    </div>
  );
}

function PanelSection({ icon, title, children }: { icon: ReactNode; title: string; children: ReactNode }) {
  return (
    <section className="px-1">
      <h3 className="mb-2 flex items-center gap-1.5 text-[13px] font-semibold text-foreground [&_svg]:size-3.5 [&_svg]:text-muted-foreground">
        {icon}
        {title}
      </h3>
      {children}
    </section>
  );
}

function PanelEmpty({ children }: { children: ReactNode }) {
  return <p className="text-[12px] leading-snug text-muted-foreground">{children}</p>;
}
