"use client";

import { useState, type FormEvent } from "react";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { OptionSelect } from "@/components/option-select";
import { ACTIVITY_KINDS, type ActivityKind } from "@/lib/pipeline";

const KIND_OPTIONS = ACTIVITY_KINDS.map((value) => ({
  value,
  label: value[0].toUpperCase() + value.slice(1),
}));

/** Log a call, note, email or meeting. ⌘/Ctrl+Enter sends it. */
export function ActivityComposer({
  onLog,
}: {
  onLog: (kind: ActivityKind, body: string) => void | Promise<void>;
}) {
  const [kind, setKind] = useState<ActivityKind>("note");
  const [body, setBody] = useState("");
  const [busy, setBusy] = useState(false);

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    const text = body.trim();
    if (!text || busy) return;
    setBusy(true);
    try {
      await onLog(kind, text);
      setBody("");
    } catch {
      // The text stays. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit}>
      <InputGroup>
        <InputGroupTextarea
          value={body}
          rows={2}
          placeholder="Log a call, note, or next step…"
          aria-label="Activity"
          onChange={(event) => setBody(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) void submit();
          }}
          className="min-h-16"
        />
        <InputGroupAddon align="block-end" className="justify-between">
          <OptionSelect
            aria-label="Activity type"
            size="sm"
            value={kind}
            options={KIND_OPTIONS}
            onValueChange={(next) => setKind(next || "note")}
            className="w-32"
          />
          {/* aria-disabled, not disabled: a disabled control dims the whole InputGroup. */}
          <InputGroupButton
            type="submit"
            variant="default"
            size="sm"
            aria-disabled={!body.trim() || busy}
            className="aria-disabled:opacity-50"
          >
            {busy ? "Saving…" : "Log"}
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>
    </form>
  );
}
