"use client";

import { useState } from "react";
import { Check, Copy, Download, RotateCcw, Trash2 } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogTitle } from "@/components/ui/dialog";
import { relativeTime, type GenerationRow } from "@/lib/studio";
import { ConfirmDialog } from "./confirm-dialog";
import { Media, StatusBadge } from "./media";

export interface GenerationDialogProps {
  // The open generation; null closes the dialog.
  g: GenerationRow | null;
  onClose: () => void;
  onReuse: (g: GenerationRow) => void;
  // Throws to keep the confirm dialog open.
  onDelete: (g: GenerationRow) => Promise<void>;
}

/** The full result with its prompt, status, and actions. Delete asks first. */
export function GenerationDialog({ g, onClose, onReuse, onDelete }: GenerationDialogProps) {
  const [copied, setCopied] = useState(false);
  const [deleting, setDeleting] = useState(false);

  async function copyPrompt(prompt: string) {
    try {
      await navigator.clipboard.writeText(prompt);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      toast("The prompt was not copied", { description: "The browser blocked the clipboard. Select the text and copy it." });
    }
  }

  return (
    <>
      <Dialog open={g !== null} onOpenChange={(open) => !open && onClose()}>
        <DialogContent className="flex max-h-[90dvh] flex-col gap-0 overflow-hidden p-0 sm:max-w-lg">
          {g ? (
            <>
              <div className="grid max-h-[50dvh] shrink-0 place-items-center overflow-hidden bg-paper">
                <Media g={g} full />
              </div>
              <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-5">
                <div className="flex flex-wrap items-center gap-2 pr-6">
                  <Badge variant="secondary" className="capitalize">
                    {g.kind}
                  </Badge>
                  <StatusBadge status={g.status} demo={g.demo} />
                  <span className="text-[12px] text-muted-foreground">{relativeTime(g.createdAt)}</span>
                </div>
                <DialogTitle className="sr-only">Generation details</DialogTitle>
                <DialogDescription className="text-[14px] leading-relaxed text-foreground">{g.prompt}</DialogDescription>
                {g.error ? (
                  <Alert variant="destructive">
                    <AlertDescription>{g.error}</AlertDescription>
                  </Alert>
                ) : null}
              </div>
              <DialogFooter className="m-0 flex-row flex-wrap justify-start rounded-none sm:justify-start">
                {g.status === "done" && g.resultUrl ? (
                  <Button
                    size="lg"
                    className="bg-brand text-white hover:bg-brand/90"
                    render={<a href={g.resultUrl} download target="_blank" rel="noopener noreferrer" />}
                  >
                    <Download />
                    Download
                  </Button>
                ) : null}
                <Button size="lg" variant="outline" onClick={() => void copyPrompt(g.prompt)}>
                  {copied ? <Check /> : <Copy />}
                  {copied ? "Copied" : "Copy prompt"}
                </Button>
                <Button size="lg" variant="outline" onClick={() => onReuse(g)}>
                  <RotateCcw />
                  Reuse prompt
                </Button>
                <Button size="lg" variant="ghost" className="ml-auto text-destructive hover:text-destructive" onClick={() => setDeleting(true)}>
                  <Trash2 />
                  Delete
                </Button>
              </DialogFooter>
            </>
          ) : null}
        </DialogContent>
      </Dialog>
      <ConfirmDialog
        open={deleting && g !== null}
        onOpenChange={setDeleting}
        title="Delete this generation?"
        description="The result and its prompt are removed from your gallery. You cannot undo this."
        confirmLabel="Delete"
        pendingLabel="Deleting…"
        onConfirm={async () => {
          if (g) await onDelete(g);
        }}
      />
    </>
  );
}
