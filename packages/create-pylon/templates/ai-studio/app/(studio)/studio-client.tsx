"use client";

import { useEffect, useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { ImagePlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { ConfirmDialog } from "@/components/studio/confirm-dialog";
import { GenerationCard } from "@/components/studio/generation-card";
import { GenerationDialog } from "@/components/studio/generation-dialog";
import { PromptBar } from "@/components/studio/prompt-bar";
import { siteConfig } from "@/lib/site.config";
import { knownKind, type GenerationKind, type GenerationRow } from "@/lib/studio";

// The studio, rendered only for a signed-in account (the page sends anyone
// else to /login). This file is the only one that talks to Pylon.
// `Generation` is an owner-scoped entity read with `db.useQuery`, so the
// gallery is private to the account and updates live: the generate mutation
// inserts a "pending" row, a background job calls the provider, then sets the
// row to the result. That change syncs to every open tab. The API token stays
// on the server.

export function Studio() {
  const { studio } = siteConfig;
  const { data: generations, synced } = db.useQuery<GenerationRow>("Generation", {
    orderBy: { createdAt: "desc" },
  });
  const [prompt, setPrompt] = useState("");
  const [kind, setKind] = useState<GenerationKind>("image");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  // The generation the delete confirm asks about.
  const [deleteId, setDeleteId] = useState<string | null>(null);

  // The dialog reads the live row, so it shows status changes as they sync.
  const open = generations.find((g) => g.id === openId) ?? null;
  const deleteOpen = deleteId !== null && generations.some((g) => g.id === deleteId);
  // A generation that leaves the gallery ends its confirm. A resync empties
  // the list and loads it again; without this the confirm would come back
  // when the row does, over whatever generation is open by then.
  useEffect(() => {
    if (deleteId !== null && !generations.some((g) => g.id === deleteId)) setDeleteId(null);
  }, [deleteId, generations]);
  // Before the first sync an empty list does not mean an empty gallery.
  const empty = synced && generations.length === 0;

  async function generate() {
    const text = prompt.trim();
    if (!text || busy) return;
    setBusy(true);
    setError(null);
    setPrompt("");
    try {
      await callFn("generate", { kind, prompt: text });
    } catch (e) {
      setPrompt((current) => current || text);
      const msg = e instanceof Error ? e.message : "The generation did not start.";
      setError(/INVALID_ARGS/.test(msg) ? "Enter a prompt of 1000 characters or fewer." : msg);
    } finally {
      setBusy(false);
    }
  }

  function reuse(g: GenerationRow) {
    setPrompt(g.prompt);
    setKind(knownKind(g.kind));
    setOpenId(null);
    window.scrollTo({ top: 0, behavior: "smooth" });
  }

  async function remove(id: string) {
    // A server call: it resolves only after the server has deleted the row.
    await reportFailure("The generation was not deleted", () => callFn("deleteGeneration", { id }));
    // Another generation may be open or selected by now.
    setDeleteId((current) => (current === id ? null : current));
    setOpenId((current) => (current === id ? null : current));
    toast("Generation deleted");
  }

  return (
    <div className="mx-auto max-w-5xl px-4 py-8">
      <PromptBar
        prompt={prompt}
        onPromptChange={setPrompt}
        kind={kind}
        kinds={studio.kinds}
        onKindChange={setKind}
        busy={busy}
        error={error}
        placeholder={studio.inputPlaceholder}
        onGenerate={() => void generate()}
      />

      {!synced && generations.length === 0 ? (
        <p role="status" className="mt-8 text-center text-[13px] text-muted-foreground">
          Loading your gallery…
        </p>
      ) : empty ? (
        <>
          <div className="mt-5 flex flex-wrap gap-2">
            {studio.examples.map((ex) => (
              <Button
                key={ex}
                variant="outline"
                size="sm"
                onClick={() => setPrompt(ex)}
                className="h-auto max-w-full rounded-full px-3 py-1.5 text-left text-[12.5px] font-normal whitespace-normal text-muted-foreground hover:text-foreground"
              >
                {ex}
              </Button>
            ))}
          </div>
          <Empty className="mt-8 border border-dashed">
            <EmptyHeader>
              <EmptyMedia variant="icon">
                <ImagePlus />
              </EmptyMedia>
              <EmptyTitle>No generations yet</EmptyTitle>
              <EmptyDescription>Write a prompt or pick an example. The result shows here.</EmptyDescription>
            </EmptyHeader>
          </Empty>
        </>
      ) : (
        <div className="mt-8 grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {generations.map((g) => (
            <GenerationCard key={g.id} g={g} onOpen={() => setOpenId(g.id)} />
          ))}
        </div>
      )}

      <GenerationDialog g={open} onClose={() => setOpenId(null)} onReuse={reuse} onRequestDelete={setDeleteId} />
      <ConfirmDialog
        // A new instance per generation, so a pending delete never shows on another one.
        key={deleteId ?? "none"}
        open={deleteOpen}
        onOpenChange={(next) => {
          if (!next) setDeleteId(null);
        }}
        title="Delete this generation?"
        description="The result and its prompt are removed from your gallery. You cannot undo this."
        confirmLabel="Delete"
        pendingLabel="Deleting…"
        onConfirm={async () => {
          if (deleteId) await remove(deleteId);
        }}
      />
      <Toaster />
    </div>
  );
}
