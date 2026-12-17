"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldGroup,
  FieldLabel,
  FieldTitle,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import { changedSettings, MAX_RATE_LIMIT, MIN_RATE_LIMIT, parseRateLimit, TIMEZONES, type SettingsView } from "@/lib/setup";

/**
 * Edits the assistant settings in a sheet from the right. Open it only after
 * the settings have loaded. `onSave` gets only the changed fields and throws
 * to show its message; the sheet closes when it resolves.
 */
export function SettingsSheet({
  open,
  onOpenChange,
  settings,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  settings: SettingsView;
  onSave: (patch: Partial<SettingsView>) => Promise<void>;
}) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent side="right" className="w-full gap-0 sm:max-w-md">
        <SheetHeader className="border-b">
          <SheetTitle>Assistant settings</SheetTitle>
          <SheetDescription>How the assistant answers, and when it stays quiet.</SheetDescription>
        </SheetHeader>
        {open ? (
          <SettingsForm
            settings={settings}
            onCancel={() => onOpenChange(false)}
            onSave={async (patch) => {
              if (Object.keys(patch).length > 0) await onSave(patch);
              onOpenChange(false);
            }}
          />
        ) : null}
      </SheetContent>
    </Sheet>
  );
}

function SettingsForm({
  settings,
  onCancel,
  onSave,
}: {
  settings: SettingsView;
  onCancel: () => void;
  onSave: (patch: Partial<SettingsView>) => Promise<void>;
}) {
  // `settings` can change while the form is open; the save compares the
  // draft with the values the form opened with.
  const [initial] = useState(settings);
  const [draft, setDraft] = useState(settings);
  // The field's text. It becomes a number only when the form is saved.
  const [rateLimit, setRateLimit] = useState(String(settings.rateLimitPerHour));
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const zones = TIMEZONES.includes(draft.timezone) ? TIMEZONES : [draft.timezone, ...TIMEZONES];
  const set = <K extends keyof SettingsView>(key: K, value: SettingsView[K]) =>
    setDraft((d) => ({ ...d, [key]: value }));

  async function submit(event: FormEvent) {
    event.preventDefault();
    const rateLimitPerHour = parseRateLimit(rateLimit);
    if (rateLimitPerHour === null) {
      setError(`Enter a whole number from ${MIN_RATE_LIMIT} to ${MAX_RATE_LIMIT} for the replies per hour.`);
      return;
    }
    setPending(true);
    setError(null);
    try {
      await onSave(changedSettings(initial, { ...draft, rateLimitPerHour }));
    } catch (err) {
      setError(err instanceof Error ? err.message : "The settings did not save.");
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="owner-name">Your name</FieldLabel>
            <Input
              id="owner-name"
              value={draft.ownerName}
              onChange={(e) => set("ownerName", e.target.value)}
              placeholder="Jordan"
            />
            <FieldDescription>The assistant uses this name when it talks about you.</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="timezone">Timezone</FieldLabel>
            <OptionSelect
              id="timezone"
              value={draft.timezone}
              options={zones.map((z) => ({ value: z, label: z }))}
              onValueChange={(z) => {
                if (z) set("timezone", z);
              }}
            />
            <FieldDescription>Reminder times use this timezone.</FieldDescription>
          </Field>
          <Field>
            <FieldLabel htmlFor="rate-limit">Replies per contact per hour</FieldLabel>
            <Input
              id="rate-limit"
              inputMode="numeric"
              value={rateLimit}
              onChange={(e) => setRateLimit(e.target.value)}
            />
            <FieldDescription>Texts past this limit are stored and not answered.</FieldDescription>
          </Field>
          <Field>
            <FieldTitle>Texts from numbers not on the allowlist</FieldTitle>
            <RadioGroup
              value={draft.unknownSenderPolicy}
              onValueChange={(v: unknown) => set("unknownSenderPolicy", v as SettingsView["unknownSenderPolicy"])}
              aria-label="Texts from numbers not on the allowlist"
            >
              <Field orientation="horizontal">
                <RadioGroupItem value="ignore" id="policy-ignore" />
                <FieldLabel htmlFor="policy-ignore" className="font-normal">
                  Do not reply
                </FieldLabel>
              </Field>
              <Field orientation="horizontal">
                <RadioGroupItem value="reply_once" id="policy-reply-once" />
                <FieldLabel htmlFor="policy-reply-once" className="font-normal">
                  Send one fixed reply
                </FieldLabel>
              </Field>
            </RadioGroup>
            <FieldDescription>Their texts are always stored under Requests.</FieldDescription>
          </Field>
          {draft.unknownSenderPolicy === "reply_once" ? (
            <Field>
              <FieldLabel htmlFor="fixed-reply">Fixed reply</FieldLabel>
              <Textarea
                id="fixed-reply"
                value={draft.unknownSenderReply}
                onChange={(e) => set("unknownSenderReply", e.target.value)}
                rows={2}
                maxLength={320}
              />
              <FieldDescription>Sent once to each number. The model does not write it.</FieldDescription>
            </Field>
          ) : null}
          <Field orientation="horizontal">
            <FieldContent>
              <FieldLabel htmlFor="paused">Pause the assistant</FieldLabel>
              <FieldDescription>Texts arrive and are stored. Nobody gets a reply.</FieldDescription>
            </FieldContent>
            <Switch id="paused" checked={draft.paused} onCheckedChange={(on: boolean) => set("paused", on)} />
          </Field>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
        </FieldGroup>
      </div>
      <SheetFooter className="flex-row justify-end border-t">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={pending}>
          {pending ? "Saving…" : "Save settings"}
        </Button>
      </SheetFooter>
    </form>
  );
}
