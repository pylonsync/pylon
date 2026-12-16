"use client";

import { useState, type FormEvent } from "react";
import { Lock, Reply } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { cn } from "@/lib/utils";

type Mode = "reply" | "note";

/**
 * The reply box under a thread. "Reply" goes to the customer; "Internal
 * note" stays with the team and gets a dashed border. ⌘/Ctrl+Enter sends.
 */
export function ReplyComposer({
  onSend,
}: {
  onSend: (body: string, internal: boolean) => void | Promise<void>;
}) {
  const [body, setBody] = useState("");
  const [mode, setMode] = useState<Mode>("reply");
  const [busy, setBusy] = useState(false);
  const internal = mode === "note";

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    const text = body.trim();
    if (!text || busy) return;
    setBusy(true);
    try {
      await onSend(text, internal);
      setBody("");
    } catch {
      // The text stays in the box so it can be sent again. The caller shows
      // the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <form
      onSubmit={submit}
      className="shrink-0 border-t p-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] md:px-6"
    >
      <Textarea
        value={body}
        rows={2}
        placeholder={internal ? "Write a note for the team. The customer does not see it." : "Write a reply to the customer…"}
        aria-label={internal ? "Internal note" : "Reply"}
        onChange={(event) => setBody(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) void submit();
        }}
        className={cn("min-h-16 resize-none md:min-h-20", internal && "border-dashed border-foreground/30 bg-muted/60")}
      />
      <div className="mt-2 flex items-center justify-between gap-2">
        <ToggleGroup
          aria-label="Message type"
          size="sm"
          variant="outline"
          spacing={0}
          value={[mode]}
          deselectable={false}
          onValueChange={(next) => {
            const value = next[0];
            if (value === "reply" || value === "note") setMode(value);
          }}
        >
          <ToggleGroupItem value="reply">
            <Reply />
            Reply
          </ToggleGroupItem>
          <ToggleGroupItem value="note">
            <Lock />
            Internal note
          </ToggleGroupItem>
        </ToggleGroup>
        <Button type="submit" size="sm" disabled={!body.trim() || busy}>
          {busy ? "Sending…" : internal ? "Add note" : "Send reply"}
        </Button>
      </div>
    </form>
  );
}
